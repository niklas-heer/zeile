//! A streamed message must read exactly like the same text parsed at once.

use super::*;
use std::cell::RefCell;
use std::collections::HashMap;

/// Every construct that spans lines, changes an earlier line, or waits for a later one. The
/// last one leaves a fence open.
const SAMPLES: &[&str] = &[
    "# Title\n\nA **bold** and *soft* line with `code`.\nIt goes on.\n\nSecond\n===\n\nThird\n---\n\nend",
    "Before\n\n```rust\nfn main() {\n\n    let a = \"```\";\n}\n```\nAfter\n\n~~~\nother fence\n\n# not a title\n~~~\n",
    "- one\n- two\n  - nested\n\n    with a paragraph\n- three\n\n1. first\n2. second\n\n7) other\n\n- [ ] todo\n- [x] done\n",
    "- tight\n- list\n\nmiddle\n\n- loose\n\n- list\n\nend\n",
    "| a | b |\n|---|--:|\n| 1 | **2** |\n| 3 | `4` |\nrow without pipes\n\ntext | with pipe\n\n| not | a table\n",
    "text\n| a | b |\n|---|---|\n| 1 | 2 |\n\nafter\n",
    "See [one] and [Two][2], also [three][].\n\nMore [one].\n\n```\n[one]\n```\n\n[one]: https://example.org/1\n[2]: <https://example.org/2> \"title\"\n\nand [three]\n\n[three]: https://example.org/3\n  'long\n  title'\n\nend [one]\n",
    "[early]: https://example.org\n\nUse [early].\n\nThen ![alt][early] and ![][early]\n\n![][early]\n\nlast\n",
    "[note]: https://example.org\n'not a title yet\nnow it is'\n\n[note] again\n\nend\n",
    "> quote\nlazy line\n\n> ```\n> code in quote\n> ```\n> - list\n>   - deeper\n\n> [q]: https://example.org\n\n[q] works\n",
    "<div>\nhtml **raw**\n</div>\n\nparagraph after\n\n<!-- comment\n\nstill -->\n\n```\ncode\n```\n<b>inline</b> text\n",
    "para\n***\npara\n***b***\n\n---\n\n- - -\n\n* * *\ntext\n",
    "    indented code\n\n    more of it\n\n  - indented list\n  - second\n\n      code in list\n\nend\n",
    "Line one\\\nline two  \nline three\n\n#\n\n##   \n\n-\n\n-\n  late\n\nend\n",
    "a\r\n\r\nb\r\n- c\r\n- d\r\n\r\n```\r\ncode\r\n```\r\n\r\nend\r\n",
    "a\r\rb\r***\rc\r\r- d\n\ne\n\nf\n",
    "Grüße 🙂 an **alle** 界\n\n- å\n- ß\n\n日本語 [リンク](https://example.org/日本)\n\n```\n界\n```\n",
    "[a](https://example.org) [b](http://example.org) [c](mailto:x@example.org)\n\n[broken](\n\n[x\n\ny]\n\n**open\n\nclosed**\n",
    "```morrow\npub fn view() {}\n```\n\n```zeile\n/threads\n```\n\ntext\n\n```mr\nx\n\n# not a title\n",
];

/// Lines whose order decides what they mean, for generated documents.
const LINES: &[&str] = &[
    "",
    "",
    "",
    "text",
    "  text",
    "    text",
    "\ttext",
    "- item",
    "  - item",
    "* item",
    "-",
    "1. one",
    "2) two",
    "- [ ] task",
    "# title",
    "===",
    "---",
    "***",
    "--",
    "```",
    "```rust",
    "~~~~",
    "    ```",
    "> quote",
    "> - item",
    ">",
    "| a | b |",
    "|---|---|",
    "|--",
    "<div>",
    "</div>",
    "<!--",
    "-->",
    "<b>",
    "[a]: https://example.org/a",
    "[b]:",
    "https://example.org/b",
    "'title",
    "title'",
    "see [a] and [b][a] and [B]",
    "![][a]",
    "**bold** `code` *it",
    "it* \\",
    "[a](https://example.org)",
];

/// Feeds `source` in the given steps and compares every state with a full parse. Also plays
/// the part of the memo: a group whose version stayed must still hold the same blocks.
fn check(source: &str, limit: usize, ends: impl IntoIterator<Item = usize>) {
    let mut stream = Stream::default();
    let mut drawn: HashMap<(usize, usize, u64), Vec<Block>> = HashMap::new();
    for end in ends {
        let text = &source[..end];
        stream.update(text, limit);
        let whole = stream.references.then(|| stream.partition());
        let mut all = Vec::new();
        let mut at = 0;
        for (n, g) in stream.groups.iter().chain(&stream.tail).enumerate() {
            assert_eq!(g.range.start, at, "groups join up in {text:?}");
            at = g.range.end;
            let blocks = match &whole {
                Some(parts) => parts[n].clone(),
                None => parse(&text[g.range.clone()], g.code),
            };
            assert_eq!(g.empty, blocks.is_empty(), "group {n} of {text:?}");
            let kept = drawn
                .entry((n, g.code, g.version))
                .or_insert_with(|| blocks.clone());
            assert_eq!(*kept, blocks, "group {n} kept its version in {text:?}");
            all.extend(blocks);
        }
        assert_eq!(at, text.len());
        assert_eq!(all, parse(text, 0), "limit {limit}, {text:?}");
    }
}

fn every_char(source: &str) -> impl Iterator<Item = usize> + '_ {
    (0..=source.len()).filter(|i| source.is_char_boundary(*i))
}

#[test]
fn a_streamed_message_equals_a_full_parse_at_every_split() {
    let joined = SAMPLES.join("\n\n");
    for source in SAMPLES.iter().copied().chain([joined.as_str()]) {
        for limit in [1, 80] {
            check(source, limit, every_char(source));
        }
        for step in [2, 7, 31] {
            let ends = every_char(source).step_by(step).chain([source.len()]);
            check(source, 1, ends);
        }
    }
}

#[test]
fn generated_documents_equal_a_full_parse() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for _ in 0..3_000 {
        let mut source = String::new();
        for _ in 0..3 + next(12) {
            source.push_str(LINES[next(LINES.len())]);
            source.push('\n');
        }
        let ends: Vec<usize> = every_char(&source).filter(|_| next(3) > 0).collect();
        check(&source, 1, ends.into_iter().chain([source.len()]));
    }
}

#[test]
fn finished_blocks_are_not_parsed_again() {
    let mut source = "A paragraph that ends here.\n\n".repeat(400);
    let mut stream = Stream::default();
    stream.update(&source, GROUP_BYTES);
    let groups = stream.groups.len();
    assert!(groups > 8, "{groups}");
    let before: Vec<u64> = stream.groups.iter().map(|g| g.version).collect();
    source.push_str("One more");
    stream.update(&source, GROUP_BYTES);
    let tail = stream.tail.as_ref().unwrap();
    assert!(source.len() - tail.range.start < 2 * GROUP_BYTES);
    let after: Vec<u64> = stream.groups.iter().map(|g| g.version).collect();
    assert_eq!(before, after);
    // Text that does not continue the old one starts over.
    stream.update("Other", GROUP_BYTES);
    assert!(stream.groups.is_empty());
    assert_eq!(stream.source, "Other");
}

thread_local! {
    static SHOWN: RefCell<(String, bool)> = RefCell::default();
}

/// What the message puts on screen: each text with its place, size, colour and style.
fn painted(streamed: bool, prefixes: &[&str]) -> Vec<String> {
    let host = crate::SimpleHost::new(zeile_core::Workspace::new());
    let state = UiState::new(Box::new(host));
    let view = |s: &UiState, _: &mut rune::Cx<UiState>| {
        let t = s.theme();
        let message = SHOWN.with_borrow(|(source, streamed)| {
            if *streamed {
                let mut replies = s.studio_ui.replies.borrow_mut();
                replies.message(&t, "thread", 0, source, true)
            } else {
                render(&t, source, "agent-turn-0-text".into(), true)
            }
        });
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec::default())
            .child(message)
    };
    SHOWN.set((String::new(), streamed));
    let mut rt = rune::Runtime::new(state, view, (700., 20_000.), rune::Env::new(true, 1.));
    for prefix in prefixes {
        SHOWN.with_borrow_mut(|(source, _)| *source = (*prefix).to_owned());
        rt.update(|_, _| {});
        rt.frame(1. / 60.);
    }
    for _ in 0..60 {
        rt.frame(1. / 60.);
    }
    rt.elements()
        .iter()
        .filter(|e| e.text.is_some() || e.fill.a > 0. || e.role == "button")
        .map(|e| {
            format!(
                "{:?} {:?} {:?} {:?} {:?} {:?}",
                e.text,
                (e.rect, e.target),
                e.role,
                e.fill,
                e.text_color,
                e.text_style
            )
        })
        .collect()
}

#[test]
fn a_streamed_message_paints_like_a_full_one() {
    for references in [false, true] {
        let source = SAMPLES[..SAMPLES.len() - 1]
            .iter()
            .filter(|s| references || !s.contains("]: "))
            .copied()
            .collect::<Vec<_>>()
            .join("\n\n")
            .repeat(2);
        let prefixes: Vec<&str> = every_char(&source)
            .step_by(211)
            .chain([source.len()])
            .map(|end| &source[..end])
            .collect();
        for end in [prefixes.len() / 3, prefixes.len()] {
            let streamed = painted(true, &prefixes[..end]);
            let full = painted(false, &prefixes[end - 1..end]);
            assert!(full.len() > 20, "{}", full.len());
            for (a, b) in streamed.iter().zip(&full) {
                assert_eq!(a, b, "references {references}");
            }
            assert_eq!(streamed.len(), full.len());
        }
    }
}
