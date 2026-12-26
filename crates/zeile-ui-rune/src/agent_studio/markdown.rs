use super::*;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use rune::Span;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

/// One rendered piece of a message, free of theme and element types so that a streamed
/// parse can be compared with a parse of the whole message.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Block {
    Line {
        text: String,
        marks: Vec<Mark>,
        quote: bool,
        title: bool,
        raw: String,
    },
    Link(String),
    Code {
        lang: String,
        code: String,
        raw: String,
        /// Position among the message's code blocks, which names its buttons.
        index: usize,
    },
    Rule,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Mark {
    start: usize,
    end: usize,
    bold: bool,
    italic: bool,
    link: bool,
    code: bool,
}

#[derive(Default)]
struct Line {
    raw: String,
    text: String,
    marks: Vec<Mark>,
    bold: bool,
    italic: bool,
    quote: bool,
    title: bool,
    link: Option<String>,
    urls: Vec<String>,
}
impl Line {
    fn push(&mut self, s: &str, code: bool) {
        let start = self.text.len();
        self.text.push_str(s);
        let link = self.link.is_some();
        if !s.is_empty() && (self.bold || self.italic || link || code) {
            self.marks.push(Mark {
                start,
                end: self.text.len(),
                bold: self.bold,
                italic: self.italic,
                link,
                code,
            });
        }
    }

    fn flush(&mut self, out: &mut Vec<Block>) {
        let raw = std::mem::take(&mut self.raw);
        let text = std::mem::take(&mut self.text);
        let marks = std::mem::take(&mut self.marks);
        if !text.trim().is_empty() {
            out.push(Block::Line {
                text,
                marks,
                quote: self.quote,
                title: self.title,
                raw,
            });
        }
        out.extend(self.urls.drain(..).map(Block::Link));
    }
}

fn parser(source: &str) -> Parser<'_> {
    Parser::new_ext(source, Options::ENABLE_TASKLISTS | Options::ENABLE_TABLES)
}

/// Turns parser events into blocks.
#[derive(Default)]
struct Builder {
    line: Line,
    fence: Option<String>,
    lists: Vec<Option<u64>>,
    code: usize,
    start: Option<usize>,
    out: Vec<Block>,
}

impl Builder {
    /// Nothing carries over into the next top-level block. HTML text, for one, waits for
    /// the block after it.
    fn settled(&self) -> bool {
        let l = &self.line;
        l.text.is_empty()
            && l.urls.is_empty()
            && l.link.is_none()
            && !(l.bold || l.italic || l.quote || l.title)
            && self.fence.is_none()
            && self.lists.is_empty()
            && self.start.is_none()
    }

    fn event(&mut self, source: &str, event: Event<'_>, span: Range<usize>) {
        let Self {
            line,
            fence,
            lists,
            code,
            start,
            out,
        } = self;
        // Container spans may cover the whole list. Start at the current item instead.
        if matches!(
            event,
            Event::Start(
                Tag::Heading { .. } | Tag::Paragraph | Tag::Item | Tag::TableHead | Tag::TableRow
            )
        ) {
            start.get_or_insert(span.start);
        }
        if matches!(
            event,
            Event::End(
                TagEnd::Heading(_)
                    | TagEnd::Paragraph
                    | TagEnd::Item
                    | TagEnd::TableHead
                    | TagEnd::TableRow
                    | TagEnd::CodeBlock
            )
        ) {
            let begin = start.take().unwrap_or(span.start);
            line.raw = source[begin.min(span.end)..span.end].trim_end().to_owned();
        }
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                line.flush(out);
                *fence = Some(match kind {
                    CodeBlockKind::Fenced(lang) => lang.to_string(),
                    _ => String::new(),
                });
            }
            Event::End(TagEnd::CodeBlock) => {
                line.marks.clear();
                out.push(Block::Code {
                    lang: fence.take().unwrap_or_default(),
                    code: std::mem::take(&mut line.text),
                    raw: std::mem::take(&mut line.raw),
                    index: *code,
                });
                *code += 1;
            }
            Event::Start(Tag::Heading { .. }) => line.title = true,
            Event::End(TagEnd::Heading(_)) => {
                line.flush(out);
                line.title = false;
            }
            Event::Start(Tag::BlockQuote(_)) => line.quote = true,
            Event::End(TagEnd::BlockQuote(_)) => {
                line.flush(out);
                line.quote = false;
            }
            Event::Start(Tag::List(first)) => {
                line.flush(out);
                lists.push(first);
            }
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                line.text
                    .push_str(&"   ".repeat(lists.len().saturating_sub(1).min(12)));
                if let Some(Some(n)) = lists.last_mut() {
                    line.text.push_str(&format!("{n}.  "));
                    *n = n.saturating_add(1);
                } else {
                    line.text.push_str("•  ");
                }
            }
            Event::Start(Tag::Strong | Tag::TableHead) => line.bold = true,
            Event::End(TagEnd::Strong) => line.bold = false,
            Event::Start(Tag::Emphasis) => line.italic = true,
            Event::End(TagEnd::Emphasis) => line.italic = false,
            Event::Start(Tag::Link { dest_url, .. })
                if dest_url.starts_with("https://") || dest_url.starts_with("http://") =>
            {
                line.link = Some(dest_url.to_string())
            }
            Event::End(TagEnd::Link) => {
                if let Some(url) = line.link.take() {
                    line.urls.push(url);
                }
            }
            Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => line.push(&s, false),
            Event::Code(s) => line.push(&s, true),
            Event::TaskListMarker(on) => line.text.push_str(if on { "☑ " } else { "☐ " }),
            Event::HardBreak => line.text.push('\n'),
            Event::SoftBreak => line.text.push(' '),
            Event::End(TagEnd::TableCell) => line.text.push_str("    "),
            Event::End(TagEnd::TableHead) => {
                line.bold = false;
                line.flush(out);
            }
            Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::TableRow) => line.flush(out),
            Event::Rule => out.push(Block::Rule),
            _ => {}
        }
    }

    fn finish(mut self) -> Vec<Block> {
        self.line.flush(&mut self.out);
        self.out
    }
}

/// The blocks of `source`, whose first code block is number `code` of its message.
fn parse(source: &str, code: usize) -> Vec<Block> {
    let mut b = Builder {
        code,
        ..Builder::default()
    };
    for (event, span) in parser(source).into_offset_iter() {
        b.event(source, event, span);
    }
    b.finish()
}

fn draw_line(t: &Theme, text_: &str, marks: &[Mark], quote: bool, title: bool, raw: &str) -> El {
    let spans: Vec<Span> = marks
        .iter()
        .map(|m| {
            let mut span = Span::new(m.start, m.end);
            if m.bold {
                span = span.bold();
            }
            if m.italic {
                span = span.italic();
            }
            if m.link {
                span = span.color(t.accent);
            }
            if m.code {
                span = span.mono().color(t.caret);
            }
            span
        })
        .collect();
    let line = copyable(text(text_.to_owned()), raw.to_owned())
        .font(if title {
            TextStyle::new(17., 700.)
        } else {
            TextStyle::new(14., 450.)
        })
        .color(if quote { t.muted } else { t.text })
        .spans(spans)
        .min_w(0.)
        .w_full()
        .wrap();
    if quote {
        el().fill(t.raised)
            .px(12.)
            .py(7.)
            .radius(6.)
            .w_full()
            .child(line)
    } else {
        line
    }
}

fn draw_code(
    t: &Theme,
    lang: &str,
    code: &str,
    raw: &str,
    index: usize,
    key: &str,
    complete: bool,
) -> El {
    let copy = code.to_owned();
    let mut header = row()
        .w_full()
        .center_y()
        .gap(10.)
        .child(small(lang, t.muted))
        .child(el().grow(1.))
        .child(
            small("Copy", t.accent)
                .key(format!("{key}-copy-{index}"))
                .role("button")
                .on_press(move |_: &mut UiState, tx: &mut rune::Tx| tx.copy(copy.clone())),
        );
    if complete && matches!(lang, "morrow" | "mr" | "zeile") {
        let source = code.to_owned();
        let suggest = lang == "zeile";
        header = header.child(
            small(
                if suggest {
                    "Use in draft"
                } else {
                    "Preview in sandbox"
                },
                t.caret,
            )
            .key(format!("{key}-preview-{index}"))
            .role("button")
            .on_press(move |s: &mut UiState| {
                let cmd = if suggest {
                    AgentStudioCmd::SuggestAction(source.clone())
                } else {
                    AgentStudioCmd::PreviewCode(source.clone())
                };
                s.host.command(UiCommand::Agent(cmd));
            }),
        );
    }
    col()
        .w_full()
        .min_w(0.)
        .gap(8.)
        .px(13.)
        .py(10.)
        .radius(8.)
        .fill(t.chrome)
        .border(1., t.hairline)
        .child(header)
        .child(
            copyable(text(code.trim_end().to_owned()), raw.to_owned())
                .font(TextStyle::new(13., 450.).mono())
                .color(t.text)
                .wrap()
                .min_w(0.)
                .w_full(),
        )
}

fn column(key: String) -> El {
    col().key(key).w_full().min_w(0.).gap(7.)
}

/// Adds `blocks` to `body`. Buttons are named after the message's `key`.
fn draw(mut body: El, t: &Theme, blocks: &[Block], key: &str, complete: bool) -> El {
    for block in blocks {
        body = body.child(match block {
            Block::Line {
                text,
                marks,
                quote,
                title,
                raw,
            } => draw_line(t, text, marks, *quote, *title, raw),
            Block::Link(url) => {
                let url = url.clone();
                small(format!("↗  {url}"), t.accent)
                    .truncate()
                    .help(url.clone())
                    .role("button")
                    .on_press(move |_: &mut UiState, tx: &mut rune::Tx| {
                        let _ = tx.open_url(&url);
                    })
            }
            Block::Code {
                lang,
                code,
                raw,
                index,
            } => draw_code(t, lang, code, raw, *index, key, complete),
            Block::Rule => el().w_full().h(1.).fill(t.hairline),
        });
    }
    body
}

pub(super) fn render(t: &Theme, source: &str, key: String, complete: bool) -> El {
    draw(column(key.clone()), t, &parse(source, 0), &key, complete)
}

/// Source a group of finished blocks holds before the next one starts. Every frame looks
/// up each group and draws the last one again, so this trades one cost for the other.
const GROUP_BYTES: usize = 1024;

/// A run of top-level blocks that later text cannot change.
#[derive(Debug, Clone)]
struct Group {
    range: Range<usize>,
    /// Code blocks in the message before this group.
    code: usize,
    /// Changes whenever the group draws differently.
    version: u64,
    /// Draws nothing, so it must not add a gap either.
    empty: bool,
}

/// A growing message, parsed from its last unfinished block on.
///
/// Markdown only closes a block when the next one starts on a line of its own, so everything
/// before that line is final, with one exception: a link reference may be defined anywhere
/// in the message. Once a definition appears, each change parses the whole message again
/// and only groups whose blocks came out differently are drawn again.
#[derive(Default)]
pub(super) struct Stream {
    source: String,
    groups: Vec<Group>,
    /// The unfinished rest of the message.
    tail: Option<Group>,
    references: bool,
    /// The blocks of every group and the tail, kept only with [`Self::references`].
    partition: Vec<Vec<Block>>,
}

fn hash(value: &impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

impl Stream {
    /// Takes the message as it reads now, closing groups at `limit` bytes.
    fn update(&mut self, source: &str, limit: usize) {
        if self.tail.is_some() && self.source == source {
            return;
        }
        if !source.starts_with(&self.source) {
            *self = Self::default();
        }
        self.source.push_str(&source[self.source.len()..]);
        let tail = self.settle(limit);
        self.tail = Some(tail);
        if self.references {
            self.partition = self.partition();
            let groups = self.groups.iter_mut().chain(&mut self.tail);
            for (group, blocks) in groups.zip(&self.partition) {
                group.version = hash(blocks);
                group.empty = blocks.is_empty();
            }
        }
    }

    /// Moves blocks that are now final out of the tail and returns what is left of it.
    fn settle(&mut self, limit: usize) -> Group {
        let (from, code) = self
            .tail
            .take()
            .map_or((0, 0), |tail| (tail.range.start, tail.code));
        let text = &self.source[from..];
        // A block may still change its kind, or never have started, until its first line ends.
        // A table needs its second line too: without it, the header is more of a paragraph.
        let mut ends = text.rmatch_indices('\n').map(|(at, _)| at + 1);
        let (one, two) = (ends.next().unwrap_or(0), ends.next().unwrap_or(0));
        let mut start = 0;
        let mut first = code;
        let mut b = Builder {
            code,
            ..Builder::default()
        };
        let mut depth = 0_usize;
        let events = parser(text).into_offset_iter();
        self.references |= events.reference_definitions().iter().next().is_some();
        for (event, span) in events {
            let final_before = match event {
                Event::Start(Tag::Table(_)) => two,
                _ => one,
            };
            if depth == 0 && span.start < final_before && b.settled() && !b.out.is_empty() {
                // Indentation before the block belongs to it.
                let line = text[..span.start]
                    .rfind(['\n', '\r'])
                    .map_or(0, |at| at + 1);
                if line >= start + limit {
                    self.groups.push(Group {
                        range: from + start..from + line,
                        code: first,
                        version: hash(&&text[start..line]),
                        empty: false,
                    });
                    start = line;
                    first = b.code;
                    b.out.clear();
                }
            }
            match event {
                Event::Start(_) => depth += 1,
                Event::End(_) => depth = depth.saturating_sub(1),
                _ => {}
            }
            b.event(text, event, span);
        }
        Group {
            range: from + start..self.source.len(),
            code: first,
            version: hash(&&text[start..]),
            empty: b.finish().is_empty(),
        }
    }

    /// The whole message parsed at once, its blocks sorted into the groups and the tail.
    fn partition(&self) -> Vec<Vec<Block>> {
        let starts: Vec<usize> = self
            .groups
            .iter()
            .chain(&self.tail)
            .map(|g| g.range.start)
            .collect();
        let mut out = Vec::with_capacity(starts.len());
        let mut b = Builder::default();
        let mut depth = 0_usize;
        for (event, span) in parser(&self.source).into_offset_iter() {
            if depth == 0 {
                while starts.get(out.len() + 1).is_some_and(|s| span.start >= *s) {
                    out.push(std::mem::take(&mut b.out));
                }
            }
            match event {
                Event::Start(_) => depth += 1,
                Event::End(_) => depth = depth.saturating_sub(1),
                _ => {}
            }
            b.event(&self.source, event, span);
        }
        out.push(b.finish());
        out.resize(starts.len(), Vec::new());
        out
    }

    /// Takes the message as it reads now and names what [`Self::group`] can draw: the
    /// position and a low guess at the height of every group that shows anything.
    pub(super) fn groups(&mut self, source: &str) -> Vec<(usize, f32)> {
        self.update(source, GROUP_BYTES);
        self.groups
            .iter()
            .chain(&self.tail)
            .enumerate()
            .filter(|(_, g)| !g.empty)
            .map(|(n, g)| (n, 18. + (g.range.len() / 120) as f32 * 18.))
            .collect()
    }

    /// Draws group `n`, reusing it when it did not change.
    pub(super) fn group(&self, t: &Theme, n: usize, key: &str, complete: bool) -> El {
        let Some(group) = self.groups.iter().chain(&self.tail).nth(n) else {
            return el();
        };
        // Equal text in another theme must draw again.
        let colors = [
            t.text, t.accent, t.caret, t.muted, t.chrome, t.raised, t.hairline, t.dim,
        ]
        .map(|c| [c.r, c.g, c.b, c.a].map(f32::to_bits));
        let id = format!("{key}-{n}");
        rune::memo(
            id.clone(),
            (group.version, group.code, complete, colors),
            || {
                let parsed;
                let blocks = if let Some(blocks) = self.partition.get(n) {
                    blocks
                } else {
                    parsed = parse(&self.source[group.range.clone()], group.code);
                    &parsed
                };
                draw(column(id), t, blocks, key, complete)
            },
        )
    }
}

fn copyable(el: El, raw: String) -> El {
    el.on_secondary_press(
        move |s: &mut UiState, _: rune::PointerPress, _: &mut rune::Tx| {
            if !raw.is_empty() {
                super::offer_copy(s, &raw);
            }
        },
    )
}

pub(super) fn format_copy(source: &str, format: &str) -> String {
    if format == "Markdown" {
        return source.into();
    }
    let slack = format == "Slack";
    let mut text = String::new();
    let mut link = None;
    let mut depth: usize = 0;
    for event in Parser::new_ext(source, Options::ENABLE_TASKLISTS | Options::ENABLE_TABLES) {
        match event {
            Event::Start(Tag::List(_)) => depth += 1,
            Event::End(TagEnd::List(_)) => depth -= 1,
            Event::Start(Tag::Item) => {
                text.push_str(&"  ".repeat(usize::min(depth.saturating_sub(1), 12)));
                text.push_str("• ");
            }
            Event::Start(Tag::Link { dest_url, .. }) => link = Some(dest_url),
            Event::End(TagEnd::Link) => {
                if let Some(href) = link.take() {
                    text.push_str(&format!(" ({href})"));
                }
            }
            Event::Start(Tag::Strong | Tag::Heading { .. }) | Event::End(TagEnd::Strong)
                if slack =>
            {
                text.push('*')
            }
            Event::Start(Tag::Emphasis) | Event::End(TagEnd::Emphasis) if slack => text.push('_'),
            Event::End(TagEnd::Heading(_)) => {
                if slack {
                    text.push('*');
                }
                text.push_str("\n\n");
            }
            Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => text.push_str(&s),
            Event::Code(s) => {
                if slack {
                    text.push_str(&format!("`{s}`"));
                } else {
                    text.push_str(&s);
                }
            }
            Event::Start(Tag::CodeBlock(_)) if slack => text.push_str("```\n"),
            Event::End(TagEnd::CodeBlock) => {
                if slack {
                    text.push_str("```");
                }
                text.push('\n');
            }
            Event::End(TagEnd::TableCell) => text.push('\t'),
            Event::End(TagEnd::Paragraph) if depth == 0 => text.push_str("\n\n"),
            Event::End(TagEnd::Item | TagEnd::TableRow | TagEnd::TableHead)
            | Event::HardBreak
            | Event::SoftBreak => text.push('\n'),
            Event::TaskListMarker(on) => text.push_str(if on { "[x] " } else { "[ ] " }),
            _ => {}
        }
    }
    text.trim_end().to_owned()
}

#[cfg(test)]
mod tests;

#[test]
fn copies_keep_code_and_link_destinations() {
    let raw = "**Review** [diff](https://example.org)\n\n```rs\nlet a = 1;\n```";
    assert_eq!(format_copy(raw, "Markdown"), raw);
    assert_eq!(
        format_copy(raw, "Slack"),
        "*Review* diff (https://example.org)\n\n```\nlet a = 1;\n```"
    );
    assert_eq!(
        format_copy(raw, "Email"),
        "Review diff (https://example.org)\n\nlet a = 1;"
    );
}
