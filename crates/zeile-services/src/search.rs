//! Workspace file index with `nucleo` fuzzy matching, and regex workspace grep.

use std::cell::RefCell;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use ignore::{DirEntry, WalkBuilder};
use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use regex::Regex;

/// Most files a [`FileIndex`] collects.
pub const MAX_INDEXED_FILES: usize = 50_000;

/// Files larger than this are skipped by [`workspace_grep`].
pub const MAX_GREP_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Directory names never walked, even when not ignored.
pub const SKIPPED_DIRS: &[&str] = &[".git", "target", "node_modules"];

/// A fuzzy picker result.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PickerCandidate {
    pub path: PathBuf,
    /// The path relative to the index root, with `/` separators.
    pub rel_path: String,
    /// The `nucleo` score; higher is better. Zero for an empty query.
    pub score: u32,
}

/// One matching line from [`workspace_grep`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SearchHit {
    pub path: PathBuf,
    pub rel_path: String,
    /// Zero-based line index.
    pub line: usize,
    /// Zero-based UTF-8 byte column of the match start.
    pub col: usize,
    /// The line without its line break.
    pub line_text: String,
    /// Byte range of the first match within `line_text`.
    pub match_start: usize,
    pub match_end: usize,
}

/// The walker shared by indexing and grep: respects `.gitignore` (even outside
/// a Git repository), shows hidden files, and skips [`SKIPPED_DIRS`].
pub(crate) fn workspace_walker(root: &Path) -> ignore::Walk {
    WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(false)
        .parents(true)
        .sort_by_file_name(std::cmp::Ord::cmp)
        .filter_entry(|e: &DirEntry| {
            let is_dir = e.file_type().is_some_and(|t| t.is_dir());
            !(is_dir
                && e.file_name()
                    .to_str()
                    .is_some_and(|n| SKIPPED_DIRS.contains(&n)))
        })
        .build()
}

fn rel_path_string(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let mut out = String::new();
    for (i, c) in rel.components().enumerate() {
        if i > 0 {
            out.push('/');
        }
        out.push_str(&c.as_os_str().to_string_lossy());
    }
    out
}

/// A snapshot of the files under a workspace root.
#[derive(Debug, Clone, Default)]
pub struct FileIndex {
    root: PathBuf,
    files: Vec<(PathBuf, String)>,
    truncated: bool,
}

/// Relative path filters. The worker applies them before ranking and limiting.
#[derive(Clone, Debug, Default)]
pub struct PathScope {
    pub suffixes: Vec<String>,
    pub excluded: Vec<String>,
}

impl PathScope {
    pub fn allows(&self, path: &str) -> bool {
        (self.suffixes.is_empty() || self.suffixes.iter().any(|suffix| path.ends_with(suffix)))
            && !self.excluded.iter().any(|part| path.contains(part))
    }
}

impl FileIndex {
    /// Walks `root`, collecting up to [`MAX_INDEXED_FILES`] files.
    #[must_use]
    pub fn build(root: &Path) -> Self {
        Self::build_with_limit(root, MAX_INDEXED_FILES)
    }

    /// Walks `root`, collecting up to `limit` files.
    #[must_use]
    pub fn build_with_limit(root: &Path, limit: usize) -> Self {
        let mut files = Vec::new();
        let mut truncated = false;
        for entry in workspace_walker(root).flatten() {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            if files.len() >= limit {
                truncated = true;
                break;
            }
            let path = entry.into_path();
            let rel = rel_path_string(root, &path);
            files.push((path, rel));
        }
        Self {
            root: root.to_path_buf(),
            files,
            truncated,
        }
    }

    /// An index over explicit paths, which may be relative to `root`.
    #[must_use]
    pub fn from_paths(root: &Path, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let files = paths
            .into_iter()
            .map(|p| {
                let abs = if p.is_absolute() { p } else { root.join(p) };
                let rel = rel_path_string(root, &abs);
                (abs, rel)
            })
            .collect();
        Self {
            root: root.to_path_buf(),
            files,
            truncated: false,
        }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.files.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// True when the walk stopped at the file limit.
    #[must_use]
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Relative paths in walk order.
    pub fn rel_paths(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|(_, r)| r.as_str())
    }

    /// The best `limit` matches for `query`, best first. An empty query
    /// returns the first `limit` files in walk order.
    #[must_use]
    pub fn fuzzy_filter(&self, query: &str, limit: usize) -> Vec<PickerCandidate> {
        self.fuzzy_filter_in(query, limit, &PathScope::default())
    }

    pub fn fuzzy_filter_in(
        &self,
        query: &str,
        limit: usize,
        scope: &PathScope,
    ) -> Vec<PickerCandidate> {
        let query = query.trim();
        if query.is_empty() {
            return self
                .files
                .iter()
                .filter(|(_, r)| scope.allows(r))
                .take(limit)
                .map(|(p, r)| PickerCandidate {
                    path: p.clone(),
                    rel_path: r.clone(),
                    score: 0,
                })
                .collect();
        }
        let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
        let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
        let mut buf = Vec::new();
        let mut scored: Vec<(u32, usize)> = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, (_, rel))| scope.allows(rel))
            .filter_map(|(i, (_, rel))| {
                pattern
                    .score(Utf32Str::new(rel, &mut buf), &mut matcher)
                    .map(|s| (s, i))
            })
            .collect();
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| self.files[a.1].1.len().cmp(&self.files[b.1].1.len()))
                .then_with(|| self.files[a.1].1.cmp(&self.files[b.1].1))
        });
        scored
            .into_iter()
            .take(limit)
            .map(|(score, i)| PickerCandidate {
                path: self.files[i].0.clone(),
                rel_path: self.files[i].1.clone(),
                score,
            })
            .collect()
    }
}

/// The least score per pattern character a word of at least
/// [`MIN_QUALITY_WORD_CHARS`] characters must reach in
/// [`fuzzy_match_with_indices`]. `nucleo` gives 16 per matched character,
/// adds bonuses for word starts and runs, and subtracts gap penalties; a
/// floor of 18 keeps abbreviations like `cmd` → `command` but rejects sparse
/// scatter like `open` → `collapse_selection`.
pub const MIN_SCORE_PER_CHAR: u32 = 18;

/// Words shorter than this skip the [`MIN_SCORE_PER_CHAR`] floor.
pub const MIN_QUALITY_WORD_CHARS: usize = 3;

thread_local! {
    static PLAIN_MATCHER: RefCell<Matcher> = RefCell::new(Matcher::new(Config::DEFAULT));
}

/// Scores `candidate` against `pattern` with `nucleo` fuzzy matching, for
/// short lists like a command palette. Returns the score (higher is better)
/// and the sorted, deduplicated **char** indices (not byte offsets) of the
/// matched characters in `candidate`.
///
/// `pattern` is split on whitespace; every word must match (scores add up).
/// Case is smart (an uppercase letter makes the word case-sensitive) and no
/// special syntax (`^`, `!`, `'`, `$`) is interpreted. A word of at least
/// [`MIN_QUALITY_WORD_CHARS`] characters whose score is below
/// [`MIN_SCORE_PER_CHAR`] per character is rejected as noise. An empty or
/// blank pattern matches everything with `Some((0, vec![]))`.
#[must_use]
pub fn fuzzy_match_with_indices(pattern: &str, candidate: &str) -> Option<(u32, Vec<usize>)> {
    PLAIN_MATCHER.with(|m| {
        let mut matcher = m.borrow_mut();
        let mut buf = Vec::new();
        let haystack = Utf32Str::new(candidate, &mut buf);
        let mut total = 0u32;
        let mut indices: Vec<u32> = Vec::new();
        for word in pattern.split_whitespace() {
            let atom = Atom::new(
                word,
                CaseMatching::Smart,
                Normalization::Smart,
                AtomKind::Fuzzy,
                false,
            );
            let score = u32::from(atom.indices(haystack, &mut matcher, &mut indices)?);
            let chars = word.chars().count();
            if chars >= MIN_QUALITY_WORD_CHARS
                && score < MIN_SCORE_PER_CHAR * u32::try_from(chars).unwrap_or(u32::MAX)
            {
                return None;
            }
            total += score;
        }
        indices.sort_unstable();
        indices.dedup();
        Some((total, indices.into_iter().map(|i| i as usize).collect()))
    })
}

fn read_text_file(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_GREP_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    fs::File::open(path).ok()?.read_to_end(&mut bytes).ok()?;
    let head = &bytes[..bytes.len().min(8192)];
    if head.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Searches every text file under `root` for the regex `pattern`, reporting
/// the first match per line, up to `max_hits` hits. Binary files, invalid
/// UTF-8, and files over [`MAX_GREP_FILE_BYTES`] are skipped.
pub fn workspace_grep(
    root: &Path,
    pattern: &str,
    max_hits: usize,
) -> Result<Vec<SearchHit>, String> {
    workspace_grep_in(root, pattern, max_hits, &PathScope::default())
}

pub fn workspace_grep_in(
    root: &Path,
    pattern: &str,
    max_hits: usize,
    scope: &PathScope,
) -> Result<Vec<SearchHit>, String> {
    let re = Regex::new(pattern).map_err(|e| e.to_string())?;
    let mut hits = Vec::new();
    if max_hits == 0 {
        return Ok(hits);
    }
    for entry in workspace_walker(root).flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        if !(scope.excluded.is_empty() && scope.suffixes.is_empty())
            && !scope.allows(&rel_path_string(root, path))
        {
            continue;
        }
        let Some(text) = read_text_file(path) else {
            continue;
        };
        let mut rel: Option<String> = None;
        for (line_idx, line) in text.split('\n').enumerate() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if let Some(m) = re.find(line) {
                let rel = rel.get_or_insert_with(|| rel_path_string(root, path));
                hits.push(SearchHit {
                    path: path.to_path_buf(),
                    rel_path: rel.clone(),
                    line: line_idx,
                    col: m.start(),
                    line_text: line.to_owned(),
                    match_start: m.start(),
                    match_end: m.end(),
                });
                if hits.len() >= max_hits {
                    return Ok(hits);
                }
            }
        }
    }
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    fn sample_tree() -> TempDir {
        let dir = TempDir::new("search");
        dir.write("src/main.rs", "fn main() {\n    println!(\"hello\");\n}\n");
        dir.write("src/picker.rs", "// fuzzy picker\npub fn pick() {}\n");
        dir.write("src/search/mod.rs", "pub fn grep() { let hello = 1; }\n");
        dir.write("README.md", "# Hello world\n");
        dir.write("target/debug/junk.rs", "hello from target\n");
        dir.write("node_modules/x/index.js", "hello\n");
        dir.write("ignored/skip.txt", "hello ignored\n");
        dir.write(".gitignore", "ignored/\n*.log\n");
        dir.write("build.log", "hello log\n");
        dir.write(".config/settings.toml", "hello = true\n");
        std::fs::write(dir.path().join("blob.bin"), b"hello\0\x01\x02").expect("write");
        dir
    }

    #[test]
    fn path_rules_apply_before_the_result_limit() {
        let dir = sample_tree();
        let scope = PathScope {
            suffixes: vec![".rs".into()],
            excluded: vec!["main".into(), "picker".into()],
        };
        let idx = FileIndex::build(dir.path());
        for q in ["", "rs"] {
            let hits = idx.fuzzy_filter_in(q, 1, &scope);
            assert_eq!(hits[0].rel_path, "src/search/mod.rs");
        }
        let hits = workspace_grep_in(dir.path(), "hello", 1, &scope).unwrap();
        assert_eq!(hits[0].rel_path, "src/search/mod.rs");
    }

    #[test]
    fn index_respects_ignores_and_skips() {
        let dir = sample_tree();
        let index = FileIndex::build(dir.path());
        let paths: Vec<&str> = index.rel_paths().collect();
        assert_eq!(
            paths,
            vec![
                ".config/settings.toml",
                ".gitignore",
                "README.md",
                "blob.bin",
                "src/main.rs",
                "src/picker.rs",
                "src/search/mod.rs",
            ]
        );
        assert!(!index.truncated());
        let capped = FileIndex::build_with_limit(dir.path(), 3);
        assert_eq!(capped.len(), 3);
        assert!(capped.truncated());
    }

    #[test]
    fn fuzzy_ranking() {
        let root = Path::new("/ws");
        let index = FileIndex::from_paths(
            root,
            [
                "crates/zeile-core/src/document.rs",
                "crates/zeile-services/src/search.rs",
                "crates/zeile-services/src/syntax.rs",
                "docs/searching.md",
                "src/main.rs",
            ]
            .map(PathBuf::from),
        );
        let hits = index.fuzzy_filter("search", 10);
        let top2: Vec<&str> = hits.iter().take(2).map(|h| h.rel_path.as_str()).collect();
        assert!(top2.contains(&"docs/searching.md"), "{top2:?}");
        assert!(
            top2.contains(&"crates/zeile-services/src/search.rs"),
            "{top2:?}"
        );
        assert!(!hits.iter().any(|h| h.rel_path == "src/main.rs"));
        assert!(hits.windows(2).all(|w| w[0].score >= w[1].score));

        let hits = index.fuzzy_filter("search.rs", 10);
        assert_eq!(hits[0].rel_path, "crates/zeile-services/src/search.rs");
        assert_eq!(
            hits[0].path,
            PathBuf::from("/ws/crates/zeile-services/src/search.rs")
        );
        assert!(hits[0].score > 0);

        let hits = index.fuzzy_filter("zsyn", 10);
        assert_eq!(hits[0].rel_path, "crates/zeile-services/src/syntax.rs");

        let hits = index.fuzzy_filter("main", 1);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rel_path, "src/main.rs");

        assert_eq!(index.fuzzy_filter("", 2).len(), 2);
        assert!(index.fuzzy_filter("qqqqzzz", 10).is_empty());
    }

    #[test]
    fn fuzzy_match_with_indices_scores_and_rejects_noise() {
        assert_eq!(
            fuzzy_match_with_indices("", "anything"),
            Some((0, Vec::new()))
        );
        assert_eq!(
            fuzzy_match_with_indices("  ", "anything"),
            Some((0, Vec::new()))
        );

        let (open_file, idx) = fuzzy_match_with_indices("open", "open_file").expect("open_file");
        assert_eq!(idx, vec![0, 1, 2, 3]);
        assert!(open_file > 0);
        // Sparse scatter is noise, not a match.
        assert_eq!(fuzzy_match_with_indices("open", "collapse_selection"), None);
        assert_eq!(fuzzy_match_with_indices("open", "goto_previous_n"), None);
        assert_eq!(fuzzy_match_with_indices("open", "save_all"), None);
        // A whole-word match elsewhere still counts, just lower.
        let (file_open, _) = fuzzy_match_with_indices("open", "file_open").expect("file_open");
        assert!(open_file > file_open);
        // Abbreviations of word starts survive the quality floor.
        assert!(fuzzy_match_with_indices("cmd", "command_palette").is_some());
        assert!(fuzzy_match_with_indices("gtd", "goto_definition").is_some());
        assert!(fuzzy_match_with_indices("of", "open_file").is_some());

        // Multiple words must all match; indices are sorted char indices.
        let (_, idx) = fuzzy_match_with_indices("file open", "open_file").expect("both");
        assert_eq!(idx, vec![0, 1, 2, 3, 5, 6, 7, 8]);
        assert_eq!(fuzzy_match_with_indices("open zzz", "open_file"), None);
        // Char indices, not bytes.
        let (_, idx) = fuzzy_match_with_indices("öf", "Öffne Datei").expect("umlaut");
        assert_eq!(idx, vec![0, 1]);
        // Smart case.
        assert!(fuzzy_match_with_indices("Open", "open_file").is_none());
        assert!(fuzzy_match_with_indices("Open", "Open File").is_some());
    }

    #[test]
    fn grep_finds_text_hits_only() {
        let dir = sample_tree();
        let hits = workspace_grep(dir.path(), "(?i)hello", 100).expect("grep");
        let got: Vec<(&str, usize, usize, usize)> = hits
            .iter()
            .map(|h| (h.rel_path.as_str(), h.line, h.match_start, h.match_end))
            .collect();
        assert_eq!(
            got,
            vec![
                (".config/settings.toml", 0, 0, 5),
                ("README.md", 0, 2, 7),
                ("src/main.rs", 1, 14, 19),
                ("src/search/mod.rs", 0, 20, 25),
            ]
        );
        assert_eq!(hits[2].line_text, "    println!(\"hello\");");
        assert_eq!(hits[2].col, 14);
        assert_eq!(
            workspace_grep(dir.path(), "hello", 2).expect("grep").len(),
            2
        );
        assert!(workspace_grep(dir.path(), "(unclosed", 10).is_err());
    }
}
