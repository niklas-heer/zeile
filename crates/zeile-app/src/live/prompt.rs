//! What a permission prompt says about something an agent made, in the person's words.
//!
//! The person did not install a live module or read its source, so its prompt names who
//! asks, what for, and what a yes means. No letter answers it: an agent decides when it
//! appears, and whoever is typing then must not approve anything.

use std::time::Instant;

use zeile_core::{Displaced, KeymapPreset};
use zeile_plugin_host::ApprovalRequest;
use zeile_protocol::live::LivePlace;
use zeile_protocol::{
    CapabilityKind, CapabilitySummary, POPUP_SURFACES, capability_of, describe_declared,
};
use zeile_ui_rune::{CapabilityAsk, LIVE_KEYS, LiveNeed, LiveNews};

use super::work::bare;
use super::{keys, side_of};
use crate::controller::Controller;

/// A capability after "wants to".
pub(super) const fn wish(kind: CapabilityKind) -> &'static str {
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
        CapabilityKind::AsyncWork => "run timers and tasks in the background",
        CapabilityKind::Terminal => "run commands in a terminal",
        CapabilityKind::Projects => "switch to another project",
        CapabilityKind::Agent => "control your agents",
        CapabilityKind::ManagePlugins => "install and remove plugins",
        CapabilityKind::SignalPlugins => "send signals to other plugins",
        CapabilityKind::ReadWorkspaceFiles => "read other files in the project",
        CapabilityKind::FetchWeb => "go online",
        CapabilityKind::BindKeys => "change what some keys do",
        CapabilityKind::AdviseCommands => "change what built-in commands do",
        CapabilityKind::ReplaceInputChrome => "draw where you type commands",
    }
}

/// What `request` asks for, after "wants to".
fn wishes(request: &ApprovalRequest) -> &'static str {
    let mut kinds = request.added.kinds.iter();
    match (kinds.next(), kinds.next()) {
        (Some(only), None) => wish(*only),
        _ => "do more",
    }
}

/// `todos panel`, `list popup`, or `lines item` for what sits in a bar or in the text.
pub(super) fn thing(module: &str, place: &LivePlace) -> String {
    let what = match place {
        LivePlace::Replace(id) if POPUP_SURFACES.contains(&id.as_str()) => "popup",
        LivePlace::Replace(_) => "panel",
        _ if side_of(place).is_some() => "panel",
        _ => "item",
    };
    format!("{} {what}", bare(module).replace('_', " "))
}

/// Everything `asks` reaches, one plain line each. A key, command or popup is named, and what
/// a key takes away is in `lost`.
fn reaches(asks: &CapabilitySummary, lost: &[Displaced], preset: KeymapPreset) -> Vec<String> {
    let takes = |name: &str| {
        let key = name.strip_prefix(LIVE_KEYS);
        key.is_some_and(|key| lost.iter().any(|lost| lost.is_of(key, preset)))
    };
    let mut lines = Vec::new();
    for kind in CapabilityKind::ALL {
        for name in &asks.externs {
            let Some(c) = capability_of(name).filter(|c| c.kind == kind) else {
                continue;
            };
            if takes(name) {
                continue;
            }
            let what = describe_declared(name);
            let mut words = what.as_deref().unwrap_or(c.description).chars();
            let first = words.next().map(|c| c.to_ascii_uppercase());
            lines.push(first.into_iter().chain(words).collect());
        }
        if kind == CapabilityKind::BindKeys {
            lines.extend(lost.iter().map(keys::spoken_loss));
        }
    }
    lines
}

const fn may(lines: &[String]) -> &'static str {
    if lines.is_empty() {
        "It reads and changes nothing in the editor."
    } else {
        "From then on it may:"
    }
}

/// What came of a permission, for the card of the agent that asked.
pub(crate) struct Answered {
    pub(super) session: String,
    pub(super) text: String,
    pub(super) failed: bool,
}

impl Answered {
    /// Takes the place of what the agent said before it could know. A question it asked
    /// still wants its answer.
    pub(super) fn tell(self, news: &mut LiveNews) {
        if news.failed || news.stopped {
            return;
        }
        news.needs = None;
        if news.asks {
            news.answered = Some(self.text);
            return;
        }
        news.text = self.text;
        news.failed = self.failed;
    }
}

impl Controller {
    /// What to tell the person after their answer to `request`. Nothing about their own code.
    pub(crate) fn answer_words(&self, request: &ApprovalRequest, yes: bool) -> Option<Answered> {
        let plugin = self.plugins.plugin(&request.name)?;
        let live = plugin.live()?;
        if self.head_is_yours(&request.name) {
            return None;
        }
        let thing = thing(&request.name, &live.place);
        let text = if yes {
            format!("The {thing} may {} now.", wishes(request))
        } else if plugin.is_held() && !plugin.has_pending_reload() && live.undo_depth() > 0 {
            format!("You did not allow this, so the {thing} goes back to the version before.")
        } else if plugin.module.is_some() && plugin.has_pending_reload()
            || self.plugins.kept_behind(&request.name).is_some()
        {
            format!("You did not allow this change. The {thing} stays as it was.")
        } else {
            format!("You did not allow the {thing}, so it is not there.")
        };
        Some(Answered {
            session: live.session.clone(),
            text,
            failed: false,
        })
    }

    /// Everything the person allowed live `modules` before, for whoever takes them over.
    pub(super) fn keeps(&self, modules: &[String]) -> Vec<(String, Vec<String>)> {
        let allowed = |name: &String, kind| {
            let live = self.plugins.plugin(name).and_then(|p| p.live());
            live.is_some_and(|live| live.granted().kinds.contains(&kind))
        };
        CapabilityKind::ALL
            .into_iter()
            .map(|kind| {
                let those = modules.iter().filter(|name| allowed(name, kind));
                (wish(kind).to_owned(), those.cloned().collect::<Vec<_>>())
            })
            .filter(|(_, those)| !those.is_empty())
            .collect()
    }

    pub(crate) fn permission_answered(&mut self, answered: Answered) {
        if let Some(news) = &mut self.live.news
            && self.live.sessions.thread(&answered.session) == Some(&news.view.thread)
        {
            answered.tell(&mut news.view);
            news.since = Instant::now();
            news.met = None;
            self.live.changed();
        } else {
            self.live.answered = Some(answered);
        }
    }

    /// What the agent whose card is up needs a yes for.
    fn news_needs(&self) -> Option<LiveNeed> {
        let news = &self.live.news.as_ref()?.view;
        if news.failed || news.stopped {
            // The bar has the question. What went wrong is said only here.
            return None;
        }
        let session = &self.live.sessions.of_thread(&news.thread)?.id;
        let theirs = |r: &ApprovalRequest| {
            self.session_that_asks(&r.name) == Some(session) && !self.head_is_yours(&r.name)
        };
        let request = self.live_requests().find(theirs)?;
        let question = self.live_ask(&request)?.0.title;
        Some(LiveNeed {
            module: request.name,
            question,
        })
    }

    pub(super) fn settle_news(&mut self) {
        let needs = self.news_needs();
        let Some(news) = self.live.news.as_mut().filter(|n| n.view.needs != needs) else {
            return;
        };
        if needs.is_some() || news.view.asks {
            news.view.needs = needs;
        } else {
            // The change is gone, and what its agent said about it is old.
            self.live.news = None;
        }
        self.live.changed();
    }

    /// What a yes to `request` allows. Replacing something means all of it, not only what is
    /// new.
    fn asked<'a>(&self, request: &'a ApprovalRequest) -> &'a CapabilitySummary {
        if self.plugins.has_offer(&request.name) {
            &request.capabilities
        } else {
            &request.added
        }
    }

    /// What the keys that `request` is about would take away.
    pub(crate) fn lost_to_request(&self, request: &ApprovalRequest) -> Vec<Displaced> {
        let name = &request.name;
        let Some(spec) = self.plugins.asked_extensions(name) else {
            return Vec::new();
        };
        // The live version still runs while the person decides to keep it. Then it goes.
        let kept = self.live.keeping.get(name).map(|kept| &*kept.live);
        let without: Vec<&str> = kept.into_iter().collect();
        // Keys that cannot work take nothing away. The question names them all the same.
        let lost = self.lost_to_plugin(name, spec, &without);
        let mut lost = lost.unwrap_or_default();
        let preset = self.ws.keymap().preset();
        let externs = self.asked(request).externs.iter();
        let asked: Vec<&str> = externs.filter_map(|e| e.strip_prefix(LIVE_KEYS)).collect();
        lost.retain(|lost| asked.iter().any(|key| lost.is_of(key, preset)));
        lost
    }

    /// How to ask about `request` when an agent wrote it: a live module, or the copy of
    /// one the person keeps. The lines say exactly what a yes allows.
    pub(crate) fn live_ask(
        &self,
        request: &ApprovalRequest,
    ) -> Option<(CapabilityAsk, Vec<String>)> {
        if let Some(ask) = self.ask_about_keys(request) {
            return Some(ask);
        }
        let offered = self.plugins.has_offer(&request.name);
        let lost = self.lost_to_request(request);
        let mut lines = reaches(self.asked(request), &lost, self.ws.keymap().preset());
        if !request.shared_modules.is_empty() {
            lines.push(format!("Uses {}", request.shared_modules.join(", ")));
        }
        let kept = self.live.keeping.get(&request.name);
        let look = self.changed_look().map_or_else(String::new, |look| {
            format!("It does not include the new look ({look}). You can keep that next. ")
        });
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
                    "The live version takes its place, also next time. {look}{}",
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
                    "Zeile installs it, so it is there next time. {look}{}",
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
        let more = wishes(request);
        let (title, why) = if self.head_is_yours(&request.name) {
            let title = format!("Let the {thing} {more}?");
            (title, "The code you saved needs this. ")
        } else {
            (format!("{client} wants its {thing} to {more}"), "")
        };
        let ask = CapabilityAsk {
            title,
            can_wait: true,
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
        let lines = reaches(&asks, &[], KeymapPreset::Helix);
        assert_eq!(lines.len(), 2);
        for line in lines {
            assert!(line.starts_with(char::is_uppercase), "{line}");
            assert!(!line.contains("editor."), "{line}");
        }
        assert_eq!(thing("live_my_todos", &LivePlace::Right), "my todos panel");
        assert_eq!(thing("live_lines", &LivePlace::Surfaces), "lines item");
    }
}
