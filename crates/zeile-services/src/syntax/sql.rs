//! SQL colors and outline, without a parser.
//!
//! Every database speaks its own SQL, and a grammar for one of them marks the others as
//! errors. Words, strings and comments look the same nearly everywhere, so Zeile reads just
//! those. A block comment or a string may run over many lines.

use super::*;

/// Lines read before the first visible one to know whether it starts inside a comment or a
/// string. Further down in a larger file, a line counts as code.
const LOOK_BACK_LINES: usize = 10_000;
/// The outline stops after this many bytes or names.
const OUTLINE_BYTES: usize = 4 * 1024 * 1024;
const OUTLINE_SYMBOLS: usize = 4096;
/// Where a name in backticks shows that a file is MySQL.
const DIALECT_BYTES: usize = 64 * 1024;
/// A longer line, such as the data of a dump, stays plain.
const MAX_LINE_BYTES: usize = 16 * 1024;

/// What the end of a line leaves open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Open {
    Code,
    /// Inside `/* */`, this many deep.
    Comment(usize),
    /// Inside `'…'`. A backslash escapes in `E'…'` and in MySQL.
    Text {
        escapes: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token {
    Comment,
    Text,
    /// A name in `"…"` or `` `…` ``.
    Quoted,
    Word,
    Number,
    /// A placeholder such as `$1`, `:name`, `@name` or `?`.
    Parameter,
    Operator,
    Dot,
    Semicolon,
    /// `$$` or `$tag$`. The body between two of them is code too.
    Dollar,
    Other,
}

const OPERATORS: &[&str] = &[
    "->>", "#>>", "<=>", "!~*", "->", "#>", "::", ":=", "<>", "!=", "<=", ">=", "||", "&&", "@>",
    "<@", "~*", "!~", "<<", ">>", "=", "<", ">", "+", "-", "*", "/", "%", "&", "|", "^", "~", "!",
    "#",
];

/// Statements, clauses and constraints. Words that are mostly used as column names, such as
/// `name`, `date` or `status`, are left out.
#[rustfmt::skip]
const KEYWORDS: &[&str] = &[
    "add", "after", "all", "alter", "always", "analyze", "and", "any", "as", "asc",
    "autoincrement", "auto_increment", "before", "begin", "between", "by", "call", "cascade",
    "case", "check", "collate", "column", "comment", "commit", "concurrently", "conflict",
    "constraint", "copy", "create", "cross", "current", "cursor", "database", "declare",
    "default", "deferrable", "deferred", "delete", "desc", "distinct", "do", "domain", "drop",
    "each", "else", "elsif", "enable", "end", "engine", "enum", "except", "exception",
    "execute", "exists", "explain", "extension", "fetch", "filter", "first", "following", "for",
    "foreign", "from", "full", "function", "generated", "grant", "group", "having", "identity",
    "if", "ignore", "ilike", "immutable", "in", "index", "inherits", "initially", "inner",
    "insert", "instead", "intersect", "into", "is", "isnull", "join", "key", "language", "last",
    "lateral", "left", "like", "limit", "lock", "loop", "materialized", "merge", "natural",
    "no", "not", "nothing", "notnull", "nulls", "of", "offset", "on", "only", "or", "order",
    "outer", "over", "partition", "policy", "pragma", "preceding", "prepare", "primary",
    "privileges", "procedure", "raise", "range", "recursive", "references", "rename", "replace",
    "restrict", "return", "returning", "returns", "revoke", "right", "rollback", "row", "rows",
    "savepoint", "schema", "select", "sequence", "set", "setof", "show", "similar", "stable",
    "stored", "strict", "table", "tablespace", "temp", "temporary", "then", "to", "transaction",
    "trigger", "truncate", "unbounded", "union", "unique", "unlogged", "update", "use", "using",
    "vacuum", "values", "view", "virtual", "volatile", "when", "where", "while", "window",
    "with", "without",
];

#[rustfmt::skip]
const TYPES: &[&str] = &[
    "bigint", "bigserial", "binary", "bit", "blob", "bool", "boolean", "bytea", "char",
    "character", "cidr", "clob", "datetime", "decimal", "double", "float", "float4", "float8",
    "geography", "geometry", "inet", "int", "int2", "int4", "int8", "integer", "interval",
    "json", "jsonb", "longblob", "longtext", "macaddr", "mediumint", "mediumtext", "money",
    "nchar", "numeric", "nvarchar", "precision", "real", "regclass", "serial", "smallint",
    "smallserial", "text", "timestamp", "timestamptz", "timetz", "tinyint", "tinytext",
    "tsquery", "tsvector", "unsigned", "uuid", "varbinary", "varchar", "varying", "vector",
    "xml",
];

#[rustfmt::skip]
const CONSTANTS: &[&str] = &[
    "current_date", "current_time", "current_timestamp", "current_user", "false", "null",
    "true",
];

/// Words before a table's name. `users(id)` after one of them is not a call.
#[rustfmt::skip]
const BEFORE_TABLE: &[&str] = &[
    "exists", "from", "index", "into", "join", "on", "only", "references", "table", "update",
    "view",
];

fn is(words: &[&str], word: &str) -> bool {
    words.iter().any(|w| w.eq_ignore_ascii_case(word))
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The length of the longest start of `s` that `keep` takes.
fn run(s: &str, keep: impl Fn(char) -> bool) -> usize {
    s.find(|c| !keep(c)).unwrap_or(s.len())
}

/// Where the comment that `s` starts inside ends, if it does, and how deep it is there.
fn close_comment(s: &str, mut depth: usize) -> (usize, usize) {
    let mut i = 0;
    while depth > 0 {
        let Some(at) = s[i..].find(['*', '/']) else {
            return (s.len(), depth);
        };
        i += at;
        if s[i..].starts_with("*/") {
            depth -= 1;
            i += 2;
        } else if s[i..].starts_with("/*") {
            depth += 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    (i, 0)
}

/// Where the text that `s` starts inside ends, after its quote.
fn close_text(s: &str, quote: char, escapes: bool) -> Option<usize> {
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            // `'it\'s'` can only be an escape, and `'c:\'` is a whole text for most databases.
            let mut ahead = chars.clone().map(|(_, c)| c);
            let inside = ahead.next() == Some(quote) && ahead.next().is_some_and(is_word);
            if escapes || inside {
                chars.next();
            }
        } else if c == quote {
            // A doubled quote is part of the text.
            if chars.next_if(|(_, next)| *next == quote).is_none() {
                return Some(i + c.len_utf8());
            }
        }
    }
    None
}

/// The length of `$$` or `$tag$` at the start of `s`.
fn dollar(s: &str) -> Option<usize> {
    let tag = run(s.strip_prefix('$')?, is_word);
    let named = !s[1..].starts_with(|c: char| c.is_ascii_digit());
    (named && s[1 + tag..].starts_with('$')).then_some(tag + 2)
}

/// Whether `doc` is written for MySQL, where a backslash escapes and `#` starts a comment.
fn is_mysql(doc: &DocumentText) -> bool {
    let end = doc.snap(ByteOffset(doc.len_bytes().min(DIALECT_BYTES)));
    doc.slice_str(ByteOffset(0), end).contains('`')
}

/// Reads one line and returns what stays open at its end.
fn scan(
    line: &str,
    mysql: bool,
    mut open: Open,
    mut found: impl FnMut(Token, Range<usize>),
) -> Open {
    let mut i = 0;
    while i < line.len() {
        let rest = &line[i..];
        let c = rest.chars().next().unwrap_or(' ');
        let (token, len) = match open {
            Open::Comment(depth) => {
                let (len, left) = close_comment(rest, depth);
                open = if left == 0 {
                    Open::Code
                } else {
                    Open::Comment(left)
                };
                (Token::Comment, len)
            }
            Open::Text { escapes } => {
                let end = close_text(rest, '\'', escapes);
                if end.is_some() {
                    open = Open::Code;
                }
                (Token::Text, end.unwrap_or(rest.len()))
            }
            Open::Code => {
                if c.is_whitespace() {
                    i += c.len_utf8();
                    continue;
                }
                let prefix =
                    usize::from(matches!(c, 'e' | 'E' | 'b' | 'B' | 'x' | 'X' | 'n' | 'N'));
                if rest.starts_with("--") || mysql && c == '#' {
                    (Token::Comment, rest.len())
                } else if let Some(inside) = rest.strip_prefix("/*") {
                    let (len, left) = close_comment(inside, 1);
                    if left > 0 {
                        open = Open::Comment(left);
                    }
                    (Token::Comment, len + 2)
                } else if rest[prefix..].starts_with('\'') {
                    let escapes = mysql || matches!(c, 'e' | 'E');
                    let end = close_text(&rest[prefix + 1..], '\'', escapes);
                    if end.is_none() {
                        open = Open::Text { escapes };
                    }
                    (Token::Text, end.map_or(rest.len(), |end| end + prefix + 1))
                } else if matches!(c, '"' | '`') {
                    let end = close_text(&rest[1..], c, false);
                    (Token::Quoted, end.map_or(rest.len(), |end| end + 1))
                } else if c.is_ascii_digit() {
                    let mut len = run(rest, is_word);
                    let after = rest[len..].strip_prefix('.');
                    if let Some(after) =
                        after.filter(|s| s.starts_with(|c: char| c.is_ascii_digit()))
                    {
                        len += 1 + run(after, is_word);
                    }
                    (Token::Number, len)
                } else if is_word(c) {
                    (Token::Word, run(rest, is_word))
                } else if let Some(len) = dollar(rest) {
                    (Token::Dollar, len)
                } else if matches!(c, '$' | ':' | '@') && rest[1..].starts_with(is_word) {
                    (Token::Parameter, 1 + run(&rest[1..], is_word))
                } else if c == '?' {
                    (
                        Token::Parameter,
                        1 + run(&rest[1..], |c| c.is_ascii_digit()),
                    )
                } else if let Some(op) = OPERATORS.iter().find(|op| rest.starts_with(**op)) {
                    (Token::Operator, op.len())
                } else {
                    let token = match c {
                        '.' => Token::Dot,
                        ';' => Token::Semicolon,
                        _ => Token::Other,
                    };
                    (token, c.len_utf8())
                }
            }
        };
        found(token, i..i + len);
        i += len;
    }
    open
}

/// The text of `line`, or nothing for one too long to read.
fn line_text(doc: &DocumentText, line: usize) -> Option<String> {
    let at = LineIdx(line);
    let len = doc.line_end_byte(at).0 - doc.line_start_byte(at).0;
    (len <= MAX_LINE_BYTES).then(|| doc.line_text_without_newline(at).into_owned())
}

/// The colors of `lines`.
pub(super) fn highlight(
    doc: &DocumentText,
    lines: Range<usize>,
) -> BTreeMap<usize, Vec<SyntaxSpan>> {
    let mut out = BTreeMap::new();
    let (mysql, mut open) = (is_mysql(doc), Open::Code);
    for line in lines.start.saturating_sub(LOOK_BACK_LINES)..lines.start {
        if let Some(text) = line_text(doc, line) {
            open = scan(&text, mysql, open, |_, _| {});
        }
    }
    for line in lines {
        let Some(text) = line_text(doc, line) else {
            continue;
        };
        let mut spans = Vec::new();
        let (mut before, mut after_dot) = ("", false);
        open = scan(&text, mysql, open, |token, at| {
            let kind = match token {
                Token::Comment => Some(SyntaxTokenKind::Comment),
                Token::Text | Token::Dollar => Some(SyntaxTokenKind::String),
                Token::Number => Some(SyntaxTokenKind::Number),
                Token::Parameter => Some(SyntaxTokenKind::Attribute),
                Token::Operator => Some(SyntaxTokenKind::Operator),
                Token::Word => word_kind(&text[at.clone()], &text[at.end..], before, after_dot),
                Token::Quoted | Token::Dot | Token::Semicolon | Token::Other => None,
            };
            // `public.users` is one name, so what came before it still counts.
            after_dot = token == Token::Dot;
            let part_of_name = after_dot || text[at.end..].starts_with('.');
            if !part_of_name {
                before = if token == Token::Word {
                    &text[at.clone()]
                } else {
                    ""
                };
            }
            if let Some(kind) = kind {
                spans.push(span(at.start, at.end, kind));
            }
        });
        push_line(&mut out, line, spans);
    }
    out
}

fn word_kind(word: &str, rest: &str, before: &str, after_dot: bool) -> Option<SyntaxTokenKind> {
    let calls = rest.starts_with('(') && !is(BEFORE_TABLE, before);
    if after_dot {
        // `u.key` is a column, whatever the word means elsewhere.
        calls.then_some(SyntaxTokenKind::Function)
    } else if is(CONSTANTS, word) {
        Some(SyntaxTokenKind::Number)
    } else if is(KEYWORDS, word)
        // Elsewhere it is mostly a column.
        || word.eq_ignore_ascii_case("type") && is(&["create", "alter", "drop"], before)
    {
        Some(SyntaxTokenKind::Keyword)
    } else if is(TYPES, word) {
        Some(SyntaxTokenKind::Type)
    } else {
        calls.then_some(SyntaxTokenKind::Function)
    }
}

/// How far a `CREATE` statement has been read.
enum Create {
    No,
    /// After `CREATE`, before what it creates.
    What,
    /// After what it creates, before its name.
    Name(&'static str),
}

/// What `CREATE` can make that belongs in an outline.
#[rustfmt::skip]
const CREATED: &[&str] = &[
    "table", "view", "index", "function", "procedure", "trigger", "type", "schema", "sequence",
    "domain", "policy",
];

/// Everything the file creates, by name.
pub(super) fn symbols(doc: &DocumentText) -> Vec<ExtractedSymbol> {
    let mut out: Vec<ExtractedSymbol> = Vec::new();
    let (mysql, mut open, mut create) = (is_mysql(doc), Open::Code, Create::No);
    // The last name may go on after a dot: `public` `.` `users`.
    let mut goes_on = false;
    for line in 0..doc.line_count() {
        if doc.line_start_byte(LineIdx(line)).0 > OUTLINE_BYTES || out.len() >= OUTLINE_SYMBOLS {
            break;
        }
        let Some(text) = line_text(doc, line) else {
            continue;
        };
        open = scan(&text, mysql, open, |token, at| {
            let word = &text[at];
            if goes_on {
                match (token, out.last_mut()) {
                    (Token::Dot, Some(last)) => return last.name.push('.'),
                    (Token::Word | Token::Quoted, Some(last)) if last.name.ends_with('.') => {
                        return last.name.push_str(unquoted(word));
                    }
                    _ => goes_on = false,
                }
            }
            create = match (&create, token) {
                (_, Token::Comment) => return,
                (_, Token::Semicolon) => Create::No,
                (_, Token::Word) if word.eq_ignore_ascii_case("create") => Create::What,
                (Create::What, Token::Word) => {
                    match CREATED.iter().find(|kind| kind.eq_ignore_ascii_case(word)) {
                        Some(kind) => Create::Name(kind),
                        None => Create::What,
                    }
                }
                (Create::Name(kind), Token::Word)
                    if is(&["if", "not", "exists", "concurrently"], word) =>
                {
                    Create::Name(kind)
                }
                // PostgreSQL names an index itself when the statement does not.
                (Create::Name(_), Token::Word) if word.eq_ignore_ascii_case("on") => Create::No,
                (Create::Name(kind), Token::Word | Token::Quoted) => {
                    out.push(ExtractedSymbol {
                        name: unquoted(word).to_owned(),
                        kind: (*kind).to_owned(),
                        line,
                        depth: 0,
                    });
                    goes_on = true;
                    Create::No
                }
                (Create::What, _) => Create::What,
                _ => Create::No,
            };
        });
    }
    out
}

/// A name without the quotes around it.
fn unquoted(name: &str) -> &str {
    let inner = name.trim_matches(['"', '`']);
    if inner.is_empty() { name } else { inner }
}

#[cfg(test)]
mod tests {
    use super::SyntaxTokenKind::{Attribute, Comment, Function, Keyword, Number, Operator, Type};
    use super::*;

    /// The colored words of every line of `src`.
    fn colors(src: &str) -> Vec<Vec<(String, SyntaxTokenKind)>> {
        let doc = DocumentText::from(src);
        let spans = highlight(&doc, 0..doc.line_count());
        src.lines()
            .enumerate()
            .map(|(i, line)| {
                let spans = spans.get(&i).into_iter().flatten();
                spans
                    .map(|s| (line[s.start_byte..s.end_byte].to_owned(), s.kind))
                    .collect()
            })
            .collect()
    }

    fn kind_of(line: &[(String, SyntaxTokenKind)], word: &str) -> Option<SyntaxTokenKind> {
        line.iter().find(|(w, _)| w == word).map(|(_, kind)| *kind)
    }

    #[test]
    fn a_table_has_its_colors() {
        let lines = colors(
            "create TABLE public.users ( -- people\n  id BIGINT NOT NULL DEFAULT 1.5,\n  \
             team_id int REFERENCES teams(id) CHECK (length(\"key\") > 0)\n);\n",
        );
        assert_eq!(
            lines[0],
            [
                ("create".into(), Keyword),
                ("TABLE".into(), Keyword),
                ("-- people".into(), Comment)
            ]
        );
        assert_eq!(kind_of(&lines[1], "BIGINT"), Some(Type));
        assert_eq!(kind_of(&lines[1], "NULL"), Some(Number));
        assert_eq!(kind_of(&lines[1], "1.5"), Some(Number));
        assert_eq!(kind_of(&lines[2], "teams"), None, "a table, not a call");
        assert_eq!(kind_of(&lines[2], "length"), Some(Function));
        assert_eq!(kind_of(&lines[2], "\"key\""), None, "a quoted name");
    }

    #[test]
    fn type_is_a_keyword_only_where_it_starts_a_statement() {
        let lines = colors("CREATE TYPE mood AS ENUM ('ok');\nselect type from t;\n");
        assert_eq!(kind_of(&lines[0], "TYPE"), Some(Keyword));
        assert_eq!(kind_of(&lines[1], "type"), None);
    }

    #[test]
    fn a_word_after_a_dot_is_a_name() {
        let lines = colors("SELECT u.key, a.b.sum(x), 'it''s' FROM app.users(id)\n");
        assert_eq!(kind_of(&lines[0], "key"), None);
        assert_eq!(kind_of(&lines[0], "sum"), Some(Function));
        assert_eq!(kind_of(&lines[0], "'it''s'"), Some(SyntaxTokenKind::String));
        assert_eq!(kind_of(&lines[0], "users"), None);
    }

    #[test]
    fn comments_and_strings_run_over_lines() {
        let src = "/* one /* two */\nselect */ select 'a\nselect -- no\nb' , E'\\'' , 'c:\\' , 1\n";
        let lines = colors(src);
        assert_eq!(
            lines[1],
            [
                ("select */".into(), Comment),
                ("select".into(), Keyword),
                ("'a".into(), SyntaxTokenKind::String)
            ]
        );
        assert_eq!(lines[2], [("select -- no".into(), SyntaxTokenKind::String)]);
        assert_eq!(kind_of(&lines[3], "E'\\''"), Some(SyntaxTokenKind::String));
        assert_eq!(
            kind_of(&lines[3], "'c:\\'"),
            Some(SyntaxTokenKind::String),
            "no escape here"
        );
        assert_eq!(kind_of(&lines[3], "1"), Some(Number));
        // A view that starts in the middle knows about the lines above it.
        let doc = DocumentText::from(src);
        let whole = highlight(&doc, 0..doc.line_count());
        assert_eq!(highlight(&doc, 2..3).get(&2), whole.get(&2));
    }

    #[test]
    fn mysql_escapes_and_comments() {
        let lines = colors("insert into `t` values ('say \\'hi\\' there', 1); # done\nselect 2;\n");
        let text = Some(SyntaxTokenKind::String);
        assert_eq!(kind_of(&lines[0], "'say \\'hi\\' there'"), text);
        assert_eq!(kind_of(&lines[0], "# done"), Some(Comment));
        assert_eq!(kind_of(&lines[1], "select"), Some(Keyword));
        // Without a name in backticks, only an escape that cannot be anything else counts.
        let lines = colors("select 'it\\'s', a #> 'c:\\', 1\n");
        assert_eq!(kind_of(&lines[0], "'it\\'s'"), text);
        assert_eq!(kind_of(&lines[0], "'c:\\'"), text);
        assert_eq!(kind_of(&lines[0], "1"), Some(Number));
    }

    #[test]
    fn parameters_casts_and_function_bodies() {
        let lines = colors("select $1, :id, @x, ?2, a::text, $fn$ begin $fn$, $$ 'ü' $$\n");
        for word in ["$1", ":id", "@x", "?2"] {
            assert_eq!(kind_of(&lines[0], word), Some(Attribute), "{word}");
        }
        assert_eq!(kind_of(&lines[0], "::"), Some(Operator));
        assert_eq!(kind_of(&lines[0], "text"), Some(Type));
        assert_eq!(kind_of(&lines[0], "$fn$"), Some(SyntaxTokenKind::String));
        assert_eq!(kind_of(&lines[0], "begin"), Some(Keyword));
        assert_eq!(kind_of(&lines[0], "'ü'"), Some(SyntaxTokenKind::String));
    }

    #[test]
    fn the_outline_lists_what_the_file_creates() {
        let doc = DocumentText::from(
            "-- create table no (id int);\nCREATE TABLE IF NOT EXISTS public.\"Users\" (id int);\n\
             create unique index concurrently\n  by_team on users (team_id);\n\
             create index on users (id);\nCREATE OR REPLACE FUNCTION add(a int) RETURNS int\n\
             insert into t values ('create table x');\ncreate materialized view `v` as select 1;\n\
             create role me;\n",
        );
        let got: Vec<_> = symbols(&doc)
            .into_iter()
            .map(|s| (s.name, s.kind, s.line))
            .collect();
        let want = [
            ("public.Users", "table", 1),
            ("by_team", "index", 3),
            ("add", "function", 5),
            ("v", "view", 7),
        ];
        let want = want.map(|(name, kind, line)| (name.to_owned(), kind.to_owned(), line));
        assert_eq!(got, want);
    }

    #[test]
    fn any_text_gives_spans_in_order_on_character_borders() {
        let bits = [
            "'", "''", "\"", "`", "/*", "*/", "--", "$$", "$a$", "$1", "e'", "\\", "ü", "日", " ",
            "\n", ".", "1.", ".5", ":", "::", "select", "(", ";", "?", "@", "#",
        ];
        let mut seed = 7_u64;
        for _ in 0..4000 {
            let mut src = String::new();
            for _ in 0..12 {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                src.push_str(bits[(seed >> 33) as usize % bits.len()]);
            }
            let doc = DocumentText::from(src.as_str());
            symbols(&doc);
            for (line, spans) in highlight(&doc, 0..doc.line_count()) {
                let text = doc.line_text_without_newline(LineIdx(line));
                let mut end = 0;
                for s in spans {
                    assert!(s.start_byte >= end && s.end_byte > s.start_byte, "{src:?}");
                    assert!(text.get(s.start_byte..s.end_byte).is_some(), "{src:?}");
                    end = s.end_byte;
                }
            }
        }
    }
}
