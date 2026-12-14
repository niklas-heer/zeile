//! Data-only line grammars. Regexes compile once from user settings.
use super::*;

#[derive(Clone, Debug)]
pub struct LineGrammar {
    tokens: regex::Regex,
    groups: Vec<(usize, SyntaxTokenKind)>,
    symbol: Option<regex::Regex>,
}
impl PartialEq for LineGrammar {
    fn eq(&self, other: &Self) -> bool {
        self.tokens.as_str() == other.tokens.as_str()
            && self.symbol.as_ref().map(regex::Regex::as_str)
                == other.symbol.as_ref().map(regex::Regex::as_str)
    }
}
impl Eq for LineGrammar {}
impl LineGrammar {
    pub fn compile(tokens: &str, symbol: Option<&str>) -> Result<Self, String> {
        let compile = |src: &str| {
            regex::RegexBuilder::new(src)
                .size_limit(512 * 1024)
                .dfa_size_limit(256 * 1024)
                .build()
                .map_err(|e| e.to_string())
        };
        let tokens = compile(tokens)?;
        let mut groups = Vec::new();
        for (i, name) in tokens.capture_names().enumerate() {
            let Some(name) = name else { continue };
            use SyntaxTokenKind::*;
            let kind = match name {
                "keyword" => Keyword,
                "type" => Type,
                "function" => Function,
                "string" => String,
                "comment" => Comment,
                "number" => Number,
                "macro" => Macro,
                "attribute" => Attribute,
                "operator" => Operator,
                _ => return Err(format!("unknown token group {name}")),
            };
            groups.push((i, kind));
        }
        if groups.is_empty() || tokens.is_match("") {
            return Err("tokens need named groups and must not match empty text".into());
        }
        let symbol = symbol.map(compile).transpose()?;
        if symbol
            .as_ref()
            .is_some_and(|re| !re.capture_names().any(|n| n == Some("name")))
        {
            return Err("symbol needs a named 'name' group".into());
        }
        Ok(Self {
            tokens,
            groups,
            symbol,
        })
    }
    fn line(doc: &DocumentText, line: usize) -> Option<String> {
        let i = LineIdx(line);
        (doc.line_end_byte(i).0 - doc.line_start_byte(i).0 <= 16384)
            .then(|| doc.line_text_without_newline(i).to_string())
    }
    pub(super) fn highlight(
        &self,
        doc: &DocumentText,
        range: Range<usize>,
    ) -> BTreeMap<usize, Vec<SyntaxSpan>> {
        let mut out = BTreeMap::new();
        for line in range {
            let Some(text) = Self::line(doc, line) else {
                continue;
            };
            let spans = self
                .tokens
                .captures_iter(&text)
                .take(512)
                .filter_map(|c| {
                    self.groups.iter().find_map(|&(idx, kind)| {
                        c.get(idx).filter(|m| !m.is_empty()).map(|m| SyntaxSpan {
                            start_byte: m.start(),
                            end_byte: m.end(),
                            kind,
                        })
                    })
                })
                .collect();
            push_line(&mut out, line, spans);
        }
        out
    }
    pub(super) fn symbols(&self, doc: &DocumentText) -> Vec<ExtractedSymbol> {
        let Some(re) = &self.symbol else {
            return vec![];
        };
        (0..doc.line_count().min(50000))
            .take_while(|&line| doc.line_start_byte(LineIdx(line)).0 < 4 * 1024 * 1024)
            .filter_map(|line| {
                let text = Self::line(doc, line)?;
                let c = re.captures(&text)?;
                let name = c.name("name")?.as_str().trim();
                if name.is_empty() || name.len() > 512 {
                    return None;
                }
                Some(ExtractedSymbol {
                    name: name.into(),
                    kind: "heading".into(),
                    line,
                    depth: 0,
                })
            })
            .take(4096)
            .collect()
    }
}
#[test]
fn user_grammar_tracks_edits_and_reopens() {
    let grammar = LineGrammar::compile(
        r"(?<comment>#.*)|(?<keyword>\btask\b)|(?<number>[0-9]+)",
        Some(r"^task (?<name>\w+)"),
    )
    .unwrap();
    let mut engine = SyntaxEngine::new();
    let id = BufferId(11);
    let doc = DocumentText::from("task Grüße 12 # 32\r\n");
    engine.parse_with_grammar(id, LanguageId::Plain, Revision(1), &doc, Some(grammar));
    let runs = engine.highlight_range(id, &doc, 0..1);
    assert_eq!(runs[&0].len(), 3);
    assert_eq!(runs[&0][1].start_byte, "task Grüße ".len());
    assert_eq!(engine.extract_symbols(id, &doc)[0].name, "Grüße");
    let doc = DocumentText::from("task 東京");
    assert!(engine.apply_edits(id, Revision(2), &[], &doc));
    assert_eq!(engine.extract_symbols(id, &doc)[0].name, "東京");
    engine.parse(id, LanguageId::Plain, Revision(3), &doc);
    assert!(engine.highlight_range(id, &doc, 0..1).is_empty());
}
