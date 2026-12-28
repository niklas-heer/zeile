//! Short wishes that fit what is open, for someone who does not know what to ask for.
//!
//! They are chosen once, when the Ask field opens, from the start of the file only.

use zeile_core::{ByteOffset, LanguageId, TextDocument};

use crate::state::UiState;

/// How much of a file is searched. It takes less than half a millisecond.
const LOOK_BYTES: usize = 256 * 1024;
pub(super) const MAX: usize = 4;

/// A wish as it goes into the field, and its icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Idea {
    pub icon: &'static str,
    pub wish: &'static str,
}

const fn idea(icon: &'static str, wish: &'static str) -> Idea {
    Idea { icon, wish }
}

const TASKS: Idea = idea("list-todo", "List the open tasks of this file in a panel");
const TODOS: Idea = idea("list-todo", "List the TODOs of this file in a panel");
const FUNCTIONS: Idea = idea("function", "Show which functions of this file are long");
const WORDS: Idea = idea("text", "Show word count and reading time below the text");
const TIMER: Idea = idea("timer", "Add a focus timer");
const CALM: Idea = idea("palette", "Give Zeile a calmer look");
const COMMIT: Idea = idea("git-branch", "Show how big my next commit is");

/// For something the person pointed at.
const THERE: [Idea; 3] = [
    idea("maximize", "Make this bigger"),
    idea("text", "Make this easier to read"),
    idea("eye", "Hide this"),
];

/// What to suggest now, without what was `asked` in this window already.
pub(super) fn now(s: &UiState, pointing: bool, asked: &[String]) -> Vec<Idea> {
    let mut ideas = Vec::new();
    if pointing {
        ideas.extend(THERE);
    } else {
        let hidden = s.host.start_page().is_some()
            || s.host.agent_studio().is_some()
            || s.host.git_workbench().is_some()
            || s.host.settings_view().is_some();
        let open = s.host.workspace().active_document().filter(|_| !hidden);
        ideas.extend(open.into_iter().flat_map(for_file));
        ideas.extend([TIMER, CALM]);
        ideas.extend((!s.host.chrome().branch.is_empty()).then_some(COMMIT));
    }
    ideas.retain(|i| asked.iter().all(|wish| wish != i.wish));
    ideas.truncate(MAX);
    ideas
}

fn for_file(doc: &TextDocument) -> Vec<Idea> {
    let text = doc.text();
    let end = text.snap(ByteOffset(text.len_bytes().min(LOOK_BYTES)));
    let start = text.slice_str(ByteOffset(0), end);
    let mut ideas = Vec::new();
    if start.contains("- [ ]") {
        ideas.push(TASKS);
    } else if start.contains("TODO") || start.contains("FIXME") {
        ideas.push(TODOS);
    }
    let extension = text.path().and_then(|p| p.extension());
    match doc.language() {
        LanguageId::Markdown | LanguageId::Org => ideas.push(WORDS),
        LanguageId::Plain => {
            if extension.is_none_or(|e| e == "txt") && !start.trim().is_empty() {
                ideas.push(WORDS);
            }
        }
        LanguageId::Json | LanguageId::Toml | LanguageId::Sql => {}
        LanguageId::Rust
        | LanguageId::Morrow
        | LanguageId::Python
        | LanguageId::JavaScript
        | LanguageId::Bash
        | LanguageId::C
        | LanguageId::Go => ideas.push(FUNCTIONS),
    }
    ideas
}

#[cfg(test)]
mod tests {
    use zeile_core::DocumentText;

    use super::*;

    fn wishes(path: &str, text: &str) -> Vec<Idea> {
        let mut text = DocumentText::from(text);
        text.set_path((!path.is_empty()).then(|| path.into()));
        for_file(&TextDocument::new(text))
    }

    #[test]
    fn ideas_fit_the_open_file() {
        assert_eq!(
            wishes("a.rs", "// TODO: x\nfn a() {}\n"),
            [TODOS, FUNCTIONS]
        );
        assert_eq!(wishes("a.py", "def a(): pass\n"), [FUNCTIONS]);
        assert_eq!(wishes("a.md", "# Trip\n- [ ] pack\n"), [TASKS, WORDS]);
        assert_eq!(wishes("", "Dear Ada,\n"), [WORDS]);
        assert_eq!(wishes("", "\n"), []);
        assert_eq!(wishes("a.json", "{}"), []);
        assert_eq!(wishes("a.csv", "a;b"), []);
    }

    #[test]
    fn every_icon_exists() {
        let all = [TASKS, TODOS, FUNCTIONS, WORDS, TIMER, CALM, COMMIT];
        for i in all.into_iter().chain(THERE) {
            assert!(crate::icons::icon_exists(i.icon), "{}", i.icon);
        }
    }

    #[test]
    fn only_the_start_of_a_large_file_is_read() {
        // A character across the limit must not be cut in half.
        let text = format!("{}TODO", "é".repeat(LOOK_BYTES));
        assert_eq!(wishes("a.txt", &format!("x{text}")), [WORDS]);
    }
}
