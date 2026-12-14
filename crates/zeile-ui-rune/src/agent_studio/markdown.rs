use super::*;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use rune::Span;

#[derive(Default)]
struct Line {
    text: String,
    spans: Vec<Span>,
    bold: bool,
    italic: bool,
    quote: bool,
    title: bool,
    link: Option<String>,
    urls: Vec<String>,
}
impl Line {
    fn push(&mut self, s: &str, t: &Theme, code: bool) {
        let start = self.text.len();
        self.text.push_str(s);
        if s.is_empty() {
            return;
        }
        let mut span = Span::new(start, self.text.len());
        if self.bold {
            span = span.bold();
        }
        if self.italic {
            span = span.italic();
        }
        if self.link.is_some() {
            span = span.color(t.accent);
        }
        if code {
            span = span.mono().color(t.caret);
        }
        if self.bold || self.italic || self.link.is_some() || code {
            self.spans.push(span);
        }
    }

    fn flush(&mut self, mut body: El, t: &Theme) -> El {
        if !self.text.trim().is_empty() {
            let style = if self.title {
                TextStyle::new(17., 700.)
            } else {
                TextStyle::new(14., 450.)
            };
            let line = text(std::mem::take(&mut self.text))
                .font(style)
                .color(if self.quote { t.muted } else { t.text })
                .spans(std::mem::take(&mut self.spans))
                .min_w(0.)
                .w_full()
                .wrap();
            body = body.child(if self.quote {
                el().fill(t.raised)
                    .px(12.)
                    .py(7.)
                    .radius(6.)
                    .w_full()
                    .child(line)
            } else {
                line
            });
        }
        self.text.clear();
        self.spans.clear();
        for url in self.urls.drain(..) {
            body = body.child(
                small(format!("↗  {url}"), t.accent)
                    .truncate()
                    .help(url.clone())
                    .role("button")
                    .on_press(move |_: &mut UiState, tx: &mut rune::Tx| {
                        let _ = tx.open_url(&url);
                    }),
            );
        }
        body
    }
}

pub(super) fn render(t: &Theme, source: &str, key: String, complete: bool) -> El {
    let mut body = col().key(key.clone()).w_full().min_w(0.).gap(7.);
    let mut line = Line::default();
    let mut block = None;
    let mut lists = Vec::new();
    let mut index = 0;
    for event in Parser::new_ext(source, Options::ENABLE_TASKLISTS | Options::ENABLE_TABLES) {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                body = line.flush(body, t);
                block = Some(match kind {
                    CodeBlockKind::Fenced(lang) => lang.to_string(),
                    _ => String::new(),
                });
            }
            Event::End(TagEnd::CodeBlock) => {
                let lang = block.take().unwrap_or_default();
                let code = std::mem::take(&mut line.text);
                let copy = code.clone();
                let mut header = row()
                    .w_full()
                    .center_y()
                    .gap(10.)
                    .child(small(lang.clone(), t.muted))
                    .child(el().grow(1.))
                    .child(
                        small("Copy", t.accent)
                            .key(format!("{key}-copy-{index}"))
                            .role("button")
                            .on_press(move |_: &mut UiState, tx: &mut rune::Tx| {
                                tx.copy(copy.clone())
                            }),
                    );
                if complete && matches!(lang.as_str(), "morrow" | "mr" | "zeile") {
                    let source = code.clone();
                    header = header.child(
                        small(
                            if lang == "zeile" {
                                "Use in draft"
                            } else {
                                "Preview in sandbox"
                            },
                            t.caret,
                        )
                        .key(format!("{key}-preview-{index}"))
                        .role("button")
                        .on_press(move |s: &mut UiState| {
                            let cmd = if lang == "zeile" {
                                AgentStudioCmd::SuggestAction(source.clone())
                            } else {
                                AgentStudioCmd::PreviewCode(source.clone())
                            };
                            s.host.command(UiCommand::Agent(cmd));
                        }),
                    );
                }
                index += 1;
                body = body.child(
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
                            text(code.trim_end().to_owned())
                                .font(TextStyle::new(13., 450.).mono())
                                .color(t.text)
                                .wrap()
                                .min_w(0.)
                                .w_full(),
                        ),
                );
            }
            Event::Start(Tag::Heading { .. }) => line.title = true,
            Event::End(TagEnd::Heading(_)) => {
                body = line.flush(body, t);
                line.title = false;
            }
            Event::Start(Tag::BlockQuote(_)) => line.quote = true,
            Event::End(TagEnd::BlockQuote(_)) => {
                body = line.flush(body, t);
                line.quote = false;
            }
            Event::Start(Tag::List(start)) => {
                body = line.flush(body, t);
                lists.push(start);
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
            Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => line.push(&s, t, false),
            Event::Code(s) => line.push(&s, t, true),
            Event::TaskListMarker(on) => line.text.push_str(if on { "☑ " } else { "☐ " }),
            Event::HardBreak => line.text.push('\n'),
            Event::SoftBreak => line.text.push(' '),
            Event::End(TagEnd::TableCell) => line.text.push_str("    "),
            Event::End(TagEnd::TableHead) => {
                line.bold = false;
                body = line.flush(body, t);
            }
            Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::TableRow) => {
                body = line.flush(body, t)
            }
            Event::Rule => body = body.child(el().w_full().h(1.).fill(t.hairline)),
            _ => {}
        }
    }
    line.flush(body, t)
}
