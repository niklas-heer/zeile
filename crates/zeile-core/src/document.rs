//! Rope-backed document text, encoding-preserving file I/O, and disk conflict
//! detection.
//!
//! The rope stores the decoded file contents exactly, including every original
//! line ending, so loading and saving round-trips byte-for-byte. Line indices
//! follow ropey's rules: `\n`, `\r\n`, a lone `\r`, and the Unicode line
//! separators all end a line, and a trailing line break starts one more (empty)
//! line.

use std::borrow::Cow;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use encoding_rs::{UTF_16BE, UTF_16LE, WINDOWS_1252};
use ropey::Rope;
use serde::{Deserialize, Serialize};
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

use crate::pos::{ByteOffset, LineIdx, Utf16Pos};

/// The line ending inserted for new lines. Existing line endings are kept as
/// they are in the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LineEnding {
    #[default]
    Lf,
    CrLf,
    Cr,
}

impl LineEnding {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
            Self::Cr => "\r",
        }
    }

    /// The most common line ending in `text`, or `Lf` when there is none.
    #[must_use]
    pub fn detect(text: &str) -> Self {
        let (mut lf, mut crlf, mut cr) = (0usize, 0usize, 0usize);
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\r' if bytes.get(i + 1) == Some(&b'\n') => {
                    crlf += 1;
                    i += 1;
                }
                b'\r' => cr += 1,
                b'\n' => lf += 1,
                _ => {}
            }
            i += 1;
        }
        if crlf > lf && crlf >= cr {
            Self::CrLf
        } else if cr > lf && cr > crlf {
            Self::Cr
        } else {
            Self::Lf
        }
    }
}

/// The on-disk encoding of a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Windows1252,
}

impl TextEncoding {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 with BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::Windows1252 => "Windows-1252",
        }
    }

    /// Decodes raw file bytes, detecting the encoding from a byte order mark or
    /// UTF-8 validity. Bytes that are neither are read as Windows-1252, which
    /// maps every byte and therefore round-trips.
    pub fn decode(bytes: &[u8]) -> Result<(String, Self), LoadError> {
        if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
            if let Ok(s) = std::str::from_utf8(rest) {
                return Ok((s.to_owned(), Self::Utf8Bom));
            }
        } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
            return UTF_16LE
                .decode_without_bom_handling_and_without_replacement(rest)
                .map(|s| (s.into_owned(), Self::Utf16Le))
                .ok_or(LoadError::Malformed(Self::Utf16Le));
        } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
            return UTF_16BE
                .decode_without_bom_handling_and_without_replacement(rest)
                .map(|s| (s.into_owned(), Self::Utf16Be))
                .ok_or(LoadError::Malformed(Self::Utf16Be));
        } else if let Ok(s) = std::str::from_utf8(bytes) {
            return Ok((s.to_owned(), Self::Utf8));
        }
        let (s, _) = WINDOWS_1252.decode_without_bom_handling(bytes);
        Ok((s.into_owned(), Self::Windows1252))
    }

    /// Encodes `text` into this encoding, including any byte order mark.
    pub fn encode(self, text: &str) -> Result<Vec<u8>, SaveError> {
        Ok(match self {
            Self::Utf8 => text.as_bytes().to_vec(),
            Self::Utf8Bom => {
                let mut out = Vec::with_capacity(text.len() + 3);
                out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
                out.extend_from_slice(text.as_bytes());
                out
            }
            Self::Utf16Le => {
                let mut out = vec![0xFF, 0xFE];
                for unit in text.encode_utf16() {
                    out.extend_from_slice(&unit.to_le_bytes());
                }
                out
            }
            Self::Utf16Be => {
                let mut out = vec![0xFE, 0xFF];
                for unit in text.encode_utf16() {
                    out.extend_from_slice(&unit.to_be_bytes());
                }
                out
            }
            Self::Windows1252 => {
                let (bytes, _, had_errors) = WINDOWS_1252.encode(text);
                if had_errors {
                    return Err(SaveError::Unencodable(self));
                }
                bytes.into_owned()
            }
        })
    }
}

/// Languages Zeile knows by file name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LanguageId {
    Rust,
    Markdown,
    /// Emacs Org-mode outlines (`.org`).
    Org,
    Morrow,
    Json,
    Toml,
    Python,
    JavaScript,
    Bash,
    C,
    Go,
    Sql,
    #[default]
    Plain,
}

/// Parse GitHub-style source fragments. Line numbers are one-based and
/// inclusive here, and converted to zero-based indices at the document.
#[must_use]
pub fn code_line_range(symbol: &str) -> Option<std::ops::RangeInclusive<usize>> {
    fn number(part: &str) -> Option<usize> {
        let digits = part.strip_prefix('L')?;
        if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok()
    }
    let (a, b) = symbol.split_once('-').unwrap_or((symbol, symbol));
    let (start, end) = (number(a)?, number(b)?);
    (start <= end).then_some(start..=end)
}

/// The same allowlist governs Markdown, workspace reads and note indexing.
/// Limit embeds to explicit source extensions, excluding hidden startup files.
#[must_use]
pub fn code_embed_language(path: &Path) -> Option<LanguageId> {
    let ext = path.extension()?.to_str()?;
    if ext.is_empty() || ext.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    match LanguageId::from_path(path) {
        LanguageId::Markdown | LanguageId::Org | LanguageId::Plain => None,
        lang => Some(lang),
    }
}

/// Splits `symbol` into an optional owning type and a function name, using
/// the qualification each language writes.
#[must_use]
pub fn code_symbol_parts(language: LanguageId, symbol: &str) -> Option<(Option<&str>, &str)> {
    fn ident(name: &str, extra: &[char]) -> bool {
        let mut chars = name.chars();
        chars
            .next()
            .is_some_and(|c| c == '_' || c.is_alphabetic() || extra.contains(&c))
            && chars.all(|c| c == '_' || c.is_alphanumeric() || extra.contains(&c))
    }
    fn dotted<'s>(symbol: &'s str, extra: &[char]) -> Option<(Option<&'s str>, &'s str)> {
        let (owner, name) = match symbol.split_once('.') {
            Some((owner, name)) => (Some(owner), name),
            None => (None, symbol),
        };
        (owner.is_none_or(|o| ident(o, extra)) && ident(name, extra)).then_some((owner, name))
    }
    match language {
        LanguageId::Rust => rust_symbol_parts(symbol),
        LanguageId::Python => dotted(symbol, &[]),
        LanguageId::JavaScript => {
            let (owner, name) = match symbol.split_once('.') {
                Some((owner, name)) => (Some(owner), name),
                None => (None, symbol),
            };
            let bare = name.strip_prefix('#').unwrap_or(name);
            (owner.is_none_or(|o| ident(o, &['$'])) && ident(bare, &['$'])).then_some((owner, name))
        }
        LanguageId::Go => {
            let unpointered = symbol
                .strip_prefix("(*")
                .and_then(|rest| rest.split_once(")."));
            match unpointered {
                Some((owner, name)) => {
                    (ident(owner, &[]) && ident(name, &[])).then_some((Some(owner), name))
                }
                None => dotted(symbol, &[]),
            }
        }
        LanguageId::C | LanguageId::Morrow => ident(symbol, &[]).then_some((None, symbol)),
        LanguageId::Bash => {
            let ok = !symbol.is_empty()
                && !symbol.starts_with('-')
                && symbol
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'));
            ok.then_some((None, symbol))
        }
        _ => None,
    }
}

/// Split a Rust function reference into an optional type and the function name.
/// Both Markdown recognition and Rust lookup use this same small grammar.
#[must_use]
pub fn rust_symbol_parts(symbol: &str) -> Option<(Option<&str>, &str)> {
    fn identifier(name: &str) -> bool {
        let bare = name.strip_prefix("r#").unwrap_or(name);
        let mut chars = bare.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        (first == '_' || first.is_alphabetic())
            && chars.all(|c| c == '_' || c.is_alphanumeric())
            && bare != "_"
    }
    let (owner, name) = match symbol.split_once("::") {
        Some((owner, name)) if identifier(owner) => (Some(owner), name),
        Some(_) => return None,
        None => (None, symbol),
    };
    identifier(name).then_some((owner, name))
}

impl LanguageId {
    /// Detects the language from a path's extension or file name.
    #[must_use]
    pub fn from_path(path: &Path) -> Self {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        match name {
            "Cargo.lock" | "Pipfile" => return Self::Toml,
            ".bashrc" | ".bash_profile" | ".profile" | ".zshrc" | "PKGBUILD" => return Self::Bash,
            _ => {}
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        match ext.as_str() {
            "rs" => Self::Rust,
            "md" | "markdown" | "mdx" => Self::Markdown,
            "org" => Self::Org,
            "mr" => Self::Morrow,
            "json" | "jsonc" => Self::Json,
            "toml" => Self::Toml,
            "py" | "pyi" => Self::Python,
            "js" | "mjs" | "cjs" | "jsx" => Self::JavaScript,
            "sh" | "bash" | "zsh" => Self::Bash,
            "c" | "h" => Self::C,
            "go" => Self::Go,
            "sql" | "ddl" | "psql" | "pgsql" => Self::Sql,
            _ => Self::Plain,
        }
    }

    /// A stable lowercase name, matching common LSP language identifiers.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Markdown => "markdown",
            Self::Org => "org",
            Self::Morrow => "morrow",
            Self::Json => "json",
            Self::Toml => "toml",
            Self::Python => "python",
            Self::JavaScript => "javascript",
            Self::Bash => "bash",
            Self::C => "c",
            Self::Go => "go",
            Self::Sql => "sql",
            Self::Plain => "plaintext",
        }
    }

    /// The stable lowercase name. Same as [`LanguageId::name`].
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.name()
    }

    /// A human-readable name for status bars and pickers.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::Markdown => "Markdown",
            Self::Org => "Org",
            Self::Morrow => "Morrow",
            Self::Json => "JSON",
            Self::Toml => "TOML",
            Self::Python => "Python",
            Self::JavaScript => "JavaScript",
            Self::Bash => "Bash",
            Self::C => "C",
            Self::Go => "Go",
            Self::Sql => "SQL",
            Self::Plain => "Plain Text",
        }
    }

    /// True for prose formats with a rich projection (Markdown and Org).
    #[must_use]
    pub const fn is_rich_prose(self) -> bool {
        matches!(self, Self::Markdown | Self::Org)
    }
}

/// How the file on disk relates to the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiskState {
    /// The file matches what was last loaded or saved (or the document has no
    /// file yet).
    Clean,
    /// The file changed on disk and the document has no unsaved changes.
    ExternallyModified,
    /// The file no longer exists.
    Missing,
    /// The file changed on disk and the document has unsaved changes.
    Conflict,
}

/// What Zeile remembers about the file as it last read or wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskFingerprint {
    pub mtime: Option<SystemTime>,
    pub len: u64,
    pub hash: u64,
}

/// Errors while loading a document.
#[derive(Debug)]
pub enum LoadError {
    Io(io::Error),
    /// The bytes claim an encoding (through a byte order mark) but are invalid.
    Malformed(TextEncoding),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "could not read file: {e}"),
            Self::Malformed(enc) => write!(f, "file is not valid {}", enc.label()),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<io::Error> for LoadError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Errors while saving a document.
#[derive(Debug)]
pub enum SaveError {
    Io(io::Error),
    /// The document has no file path.
    NoPath,
    /// The text contains characters the target encoding cannot represent.
    Unencodable(TextEncoding),
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "could not write file: {e}"),
            Self::NoPath => f.write_str("buffer has no file name"),
            Self::Unencodable(enc) => {
                write!(
                    f,
                    "text contains characters that {} cannot store",
                    enc.label()
                )
            }
        }
    }
}

impl std::error::Error for SaveError {}

impl From<io::Error> for SaveError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Result of a successful save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveReport {
    pub path: PathBuf,
    pub bytes_written: usize,
}

/// FNV-1a 64-bit hasher, used for cheap content fingerprints.
#[derive(Debug, Clone, Copy)]
pub struct Fnv1a(u64);

impl Default for Fnv1a {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv1a {
    pub fn update(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }

    #[must_use]
    pub const fn finish(self) -> u64 {
        self.0
    }

    #[must_use]
    pub fn hash(bytes: &[u8]) -> u64 {
        let mut h = Self::default();
        h.update(bytes);
        h.finish()
    }
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Makes `path` absolute against the current directory and removes `.` and
/// `..` components lexically, without touching the file system.
///
/// Symbolic links are not resolved, so a symlinked file keeps its link path.
/// When the current directory is unknown a relative path stays relative but
/// is still cleaned.
#[must_use]
pub fn normalize_path(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                // `..` at the root stays at the root.
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(Component::ParentDir.as_os_str()),
            },
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(Component::CurDir.as_os_str());
    }
    out
}

/// Document text backed by a rope, with its file metadata.
#[derive(Debug, Clone, Default)]
pub struct DocumentText {
    rope: Rope,
    line_ending: LineEnding,
    encoding: TextEncoding,
    path: Option<PathBuf>,
    disk: Option<DiskFingerprint>,
    saved_text_hash: Option<u64>,
}

impl From<&str> for DocumentText {
    fn from(text: &str) -> Self {
        Self {
            rope: Rope::from_str(text),
            line_ending: LineEnding::detect(text),
            ..Self::default()
        }
    }
}

impl From<String> for DocumentText {
    fn from(text: String) -> Self {
        Self::from(text.as_str())
    }
}

impl fmt::Display for DocumentText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for chunk in self.rope.chunks() {
            f.write_str(chunk)?;
        }
        Ok(())
    }
}

impl DocumentText {
    /// An empty document.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes raw bytes, detecting encoding and line ending.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, LoadError> {
        let (text, encoding) = TextEncoding::decode(bytes)?;
        let mut doc = Self::from(text.as_str());
        doc.encoding = encoding;
        Ok(doc)
    }

    /// Loads a file and remembers its disk fingerprint.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, LoadError> {
        let path = path.as_ref();
        let bytes = fs::read(path)?;
        let meta = fs::metadata(path)?;
        let mut doc = Self::from_bytes(&bytes)?;
        doc.path = Some(normalize_path(path));
        doc.disk = Some(DiskFingerprint {
            mtime: meta.modified().ok(),
            len: meta.len(),
            hash: Fnv1a::hash(&bytes),
        });
        doc.saved_text_hash = Some(doc.content_hash());
        Ok(doc)
    }

    /// Loads the file at `path`, which had `text` when it was written. Another text there now
    /// counts as a change on disk nobody has seen yet.
    pub fn load_written(path: impl AsRef<Path>, text: &str) -> Result<Self, LoadError> {
        let mut doc = Self::load(path)?;
        if doc.rope != *text {
            doc.disk = None;
            doc.saved_text_hash = Some(Self::from(text).content_hash());
        }
        Ok(doc)
    }

    /// The underlying rope, for read-only consumers such as syntax services.
    #[must_use]
    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Sets the file path, made absolute with [`normalize_path`]. The next
    /// conflict check treats any existing file at the new path as unknown.
    pub fn set_path(&mut self, path: Option<PathBuf>) {
        let path = path.map(|p| normalize_path(&p));
        if self.path != path {
            self.disk = None;
        }
        self.path = path;
    }

    #[must_use]
    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    pub fn set_line_ending(&mut self, line_ending: LineEnding) {
        self.line_ending = line_ending;
    }

    #[must_use]
    pub fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    pub fn set_encoding(&mut self, encoding: TextEncoding) {
        self.encoding = encoding;
    }

    #[must_use]
    pub fn disk_fingerprint(&self) -> Option<DiskFingerprint> {
        self.disk
    }

    /// Takes over another document's file metadata (path, encoding, line
    /// ending, disk fingerprint, saved hash). Used after reloading from disk.
    pub fn adopt_file_state(&mut self, other: &Self) {
        self.path.clone_from(&other.path);
        self.encoding = other.encoding;
        self.line_ending = other.line_ending;
        self.disk = other.disk;
        self.saved_text_hash = other.saved_text_hash;
    }

    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rope.len_bytes() == 0
    }

    /// FNV-1a hash of the decoded UTF-8 text.
    #[must_use]
    pub fn content_hash(&self) -> u64 {
        let mut h = Fnv1a::default();
        for chunk in self.rope.chunks() {
            h.update(chunk.as_bytes());
        }
        h.finish()
    }

    /// True when the text differs from what was last loaded or saved. Costs a
    /// pass over the text.
    #[must_use]
    pub fn differs_from_saved(&self) -> bool {
        match self.saved_text_hash {
            Some(h) => h != self.content_hash(),
            None => !self.is_empty(),
        }
    }

    // ----- positions -------------------------------------------------------

    /// Clamps `offset` to the text and moves it back to a char boundary.
    #[must_use]
    pub fn snap(&self, offset: ByteOffset) -> ByteOffset {
        let b = offset.0.min(self.rope.len_bytes());
        // Rope chunks always start on UTF-8 boundaries. Check the local
        // bytes instead of walking the tree twice to convert via char indices.
        let (chunk, start, _, _) = self.rope.chunk_at_byte(b);
        ByteOffset(start + chunk.floor_char_boundary(b - start))
    }

    #[must_use]
    pub fn is_char_boundary(&self, offset: ByteOffset) -> bool {
        offset.0 <= self.rope.len_bytes() && self.snap(offset) == offset
    }

    /// The char at `offset`, if any.
    #[must_use]
    pub fn char_at(&self, offset: ByteOffset) -> Option<char> {
        if offset.0 >= self.rope.len_bytes() {
            return None;
        }
        self.rope.get_char(self.rope.byte_to_char(offset.0))
    }

    /// The char before `offset`, if any.
    #[must_use]
    pub fn char_before(&self, offset: ByteOffset) -> Option<char> {
        let c = self.rope.byte_to_char(offset.0.min(self.rope.len_bytes()));
        c.checked_sub(1).and_then(|c| self.rope.get_char(c))
    }

    /// Byte offset of the char after the one at `offset`.
    #[must_use]
    pub fn next_char(&self, offset: ByteOffset) -> ByteOffset {
        let off = self.snap(offset);
        match self.char_at(off) {
            Some(c) => ByteOffset(off.0 + c.len_utf8()),
            None => off,
        }
    }

    /// Byte offset of the char before `offset`.
    #[must_use]
    pub fn prev_char(&self, offset: ByteOffset) -> ByteOffset {
        let off = self.snap(offset);
        match self.char_before(off) {
            Some(c) => ByteOffset(off.0 - c.len_utf8()),
            None => off,
        }
    }

    /// The next extended grapheme cluster boundary after `offset`.
    #[must_use]
    pub fn next_grapheme(&self, offset: ByteOffset) -> ByteOffset {
        let len = self.rope.len_bytes();
        let off = self.snap(offset).0;
        if off >= len {
            return ByteOffset(len);
        }
        let (mut chunk, mut chunk_start, _, _) = self.rope.chunk_at_byte(off);
        let mut cursor = GraphemeCursor::new(off, len, true);
        loop {
            match cursor.next_boundary(chunk, chunk_start) {
                Ok(Some(n)) => return ByteOffset(n),
                Ok(None) => return ByteOffset(len),
                Err(GraphemeIncomplete::NextChunk) => {
                    chunk_start += chunk.len();
                    chunk = self.rope.chunk_at_byte(chunk_start).0;
                }
                Err(GraphemeIncomplete::PreContext(n)) => {
                    let (ctx, ctx_start, _, _) = self.rope.chunk_at_byte(n.saturating_sub(1));
                    cursor.provide_context(ctx, ctx_start);
                }
                Err(_) => return self.next_char(ByteOffset(off)),
            }
        }
    }

    /// The previous extended grapheme cluster boundary before `offset`.
    #[must_use]
    pub fn prev_grapheme(&self, offset: ByteOffset) -> ByteOffset {
        let len = self.rope.len_bytes();
        let off = self.snap(offset).0;
        if off == 0 {
            return ByteOffset(0);
        }
        let (mut chunk, mut chunk_start, _, _) = self.rope.chunk_at_byte(off);
        let mut cursor = GraphemeCursor::new(off, len, true);
        loop {
            match cursor.prev_boundary(chunk, chunk_start) {
                Ok(Some(n)) => return ByteOffset(n),
                Ok(None) => return ByteOffset(0),
                Err(GraphemeIncomplete::PrevChunk) => {
                    let (c, s, _, _) = self.rope.chunk_at_byte(chunk_start.saturating_sub(1));
                    chunk = c;
                    chunk_start = s;
                }
                Err(GraphemeIncomplete::PreContext(n)) => {
                    let (ctx, ctx_start, _, _) = self.rope.chunk_at_byte(n.saturating_sub(1));
                    cursor.provide_context(ctx, ctx_start);
                }
                Err(_) => return self.prev_char(ByteOffset(off)),
            }
        }
    }

    /// Number of lines, counting the empty line after a trailing line break.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    /// Index of the last line.
    #[must_use]
    pub fn last_line(&self) -> LineIdx {
        LineIdx(self.rope.len_lines().saturating_sub(1))
    }

    /// Byte offset where `line` starts, or the text length past the end.
    #[must_use]
    pub fn line_start_byte(&self, line: LineIdx) -> ByteOffset {
        if line.0 >= self.rope.len_lines() {
            return ByteOffset(self.rope.len_bytes());
        }
        ByteOffset(self.rope.line_to_byte(line.0))
    }

    /// Byte offset where `line`'s content ends, before its line break.
    #[must_use]
    pub fn line_end_byte(&self, line: LineIdx) -> ByteOffset {
        if line.0 >= self.rope.len_lines() {
            return ByteOffset(self.rope.len_bytes());
        }
        let full_end = self.line_end_byte_with_newline(line);
        ByteOffset(full_end.0 - self.line_break_len(line))
    }

    /// Byte offset just past `line`'s line break (the next line's start).
    #[must_use]
    pub fn line_end_byte_with_newline(&self, line: LineIdx) -> ByteOffset {
        self.line_start_byte(LineIdx(line.0 + 1))
    }

    fn line_break_len(&self, line: LineIdx) -> usize {
        let slice = self.rope.line(line.0);
        let n = slice.len_chars();
        if n == 0 {
            return 0;
        }
        match slice.char(n - 1) {
            '\n' if n >= 2 && slice.char(n - 2) == '\r' => 2,
            '\n' | '\r' | '\u{0B}' | '\u{0C}' => 1,
            '\u{85}' => 2,
            '\u{2028}' | '\u{2029}' => 3,
            _ => 0,
        }
    }

    /// The text of `line` without its line break.
    #[must_use]
    pub fn line_text_without_newline(&self, line: LineIdx) -> Cow<'_, str> {
        self.slice_str(self.line_start_byte(line), self.line_end_byte(line))
    }

    /// The line containing `offset`.
    #[must_use]
    pub fn byte_to_line(&self, offset: ByteOffset) -> LineIdx {
        LineIdx(self.rope.byte_to_line(offset.0.min(self.rope.len_bytes())))
    }

    /// The line containing `offset` and the byte column within that line.
    #[must_use]
    pub fn line_col_bytes(&self, offset: ByteOffset) -> (LineIdx, usize) {
        let off = offset.0.min(self.rope.len_bytes());
        let line = self.byte_to_line(ByteOffset(off));
        (line, off - self.line_start_byte(line).0)
    }

    /// The text between two byte offsets (clamped and snapped to chars).
    #[must_use]
    pub fn slice_str(&self, start: ByteOffset, end: ByteOffset) -> Cow<'_, str> {
        let start = self.snap(start);
        let end = self.snap(end).max(start);
        let slice = self.rope.byte_slice(start.0..end.0);
        match slice.as_str() {
            Some(s) => Cow::Borrowed(s),
            None => Cow::Owned(slice.to_string()),
        }
    }

    /// Can both edit endpoints be computed from the start row and byte column?
    /// Stay in one chunk and cap the scan. Use the full line lookup for edits
    /// adjacent to a CR, since they can split or join a CRLF pair.
    pub(crate) fn edit_stays_on_line(&self, start: usize, end: usize, insert: &str) -> bool {
        const BREAKS: [char; 7] = [
            '\n', '\r', '\u{0b}', '\u{0c}', '\u{85}', '\u{2028}', '\u{2029}',
        ];
        if end - start > 256 || insert.len() > 256 || insert.contains(BREAKS) {
            return false;
        }
        let (chunk, base, _, _) = self.rope.chunk_at_byte(start);
        let at = start - base;
        if start > 0 && (at == 0 || chunk.as_bytes()[at - 1] == b'\r') {
            return false;
        }
        chunk
            .get(at..end - base)
            .is_some_and(|removed| !removed.contains(BREAKS))
    }

    /// The bytes from `byte` to the end of the rope chunk that contains it,
    /// for `tree_sitter::Parser::parse_with`. Empty past the end of the text.
    #[must_use]
    pub fn chunks_for_tree_sitter(&self, byte: usize) -> &[u8] {
        if byte >= self.rope.len_bytes() {
            return &[];
        }
        let (chunk, chunk_start, _, _) = self.rope.chunk_at_byte(byte);
        &chunk.as_bytes()[byte - chunk_start..]
    }

    /// Converts a byte offset to an LSP UTF-16 position.
    #[must_use]
    pub fn byte_to_utf16(&self, offset: ByteOffset) -> Utf16Pos {
        let off = self.snap(offset).0;
        let line = self.rope.byte_to_line(off);
        let line_char = self.rope.line_to_char(line);
        let char_idx = self.rope.byte_to_char(off);
        let character =
            self.rope.char_to_utf16_cu(char_idx) - self.rope.char_to_utf16_cu(line_char);
        Utf16Pos {
            line: u32::try_from(line).unwrap_or(u32::MAX),
            character: u32::try_from(character).unwrap_or(u32::MAX),
        }
    }

    /// Converts an LSP UTF-16 position to a byte offset, clamping to the line's
    /// content and to the last line.
    #[must_use]
    pub fn utf16_to_byte(&self, pos: Utf16Pos) -> ByteOffset {
        let line = LineIdx((pos.line as usize).min(self.last_line().0));
        let line_char = self.rope.line_to_char(line.0);
        let end_char = self.rope.byte_to_char(self.line_end_byte(line).0);
        let base = self.rope.char_to_utf16_cu(line_char);
        let max = self.rope.char_to_utf16_cu(end_char);
        let target = (base + pos.character as usize).min(max);
        ByteOffset(self.rope.char_to_byte(self.rope.utf16_cu_to_char(target)))
    }

    // ----- mutation (crate-internal; go through transactions) --------------

    pub(crate) fn replace_range(&mut self, start: usize, end: usize, insert: &str) {
        let start_char = self.rope.byte_to_char(start);
        if end > start {
            let end_char = self.rope.byte_to_char(end);
            self.rope.remove(start_char..end_char);
        }
        if !insert.is_empty() {
            self.rope.insert(start_char, insert);
        }
    }

    // ----- file I/O --------------------------------------------------------

    /// The document encoded for disk in its original encoding.
    pub fn to_bytes(&self) -> Result<Vec<u8>, SaveError> {
        self.encoding.encode(&self.to_string())
    }

    /// Atomically saves to the document's path.
    pub fn save(&mut self) -> Result<SaveReport, SaveError> {
        let path = self.path.clone().ok_or(SaveError::NoPath)?;
        self.write_atomic(&path)
    }

    /// Atomically saves to `path` and makes it the document's path. This
    /// overwrites an existing file at `path` without asking; callers decide
    /// whether that is allowed.
    pub fn save_as(&mut self, path: impl AsRef<Path>) -> Result<SaveReport, SaveError> {
        let path = normalize_path(path.as_ref());
        let report = self.write_atomic(&path)?;
        self.path = Some(path);
        Ok(report)
    }

    /// Writes a temporary file next to the target, syncs it, and renames it
    /// over the target. A symlinked target keeps its link.
    ///
    /// On Unix, when the target exists the temporary file is created with mode
    /// `0o600` before any byte is written and gets the target's permissions
    /// only right before the rename, so a private file is never readable by
    /// others at any point. A new file gets the usual umask-based mode.
    fn write_atomic(&mut self, path: &Path) -> Result<SaveReport, SaveError> {
        let bytes = self.to_bytes()?;
        let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let file_name = target.file_name().ok_or(SaveError::NoPath)?;
        let dir = match target.parent() {
            Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let tmp = dir.join(format!(
            ".{}.zeile-{}-{}.tmp",
            file_name.to_string_lossy(),
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let existing = fs::metadata(&target).ok();
        let result = (|| -> io::Result<()> {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            if existing.is_some() {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&tmp)?;
            file.write_all(&bytes)?;
            if let Some(meta) = &existing {
                // Keep the original file's permissions.
                file.set_permissions(meta.permissions())?;
            }
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &target)?;
            if let Ok(d) = fs::File::open(&dir) {
                // Best effort: persist the rename on file systems that need it.
                let _ = d.sync_all();
            }
            Ok(())
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&tmp);
            return Err(SaveError::Io(e));
        }
        let meta = fs::metadata(&target)?;
        self.disk = Some(DiskFingerprint {
            mtime: meta.modified().ok(),
            len: meta.len(),
            hash: Fnv1a::hash(&bytes),
        });
        self.saved_text_hash = Some(self.content_hash());
        Ok(SaveReport {
            path: path.to_path_buf(),
            bytes_written: bytes.len(),
        })
    }

    /// Compares the file on disk with what was last loaded or saved.
    ///
    /// Uses modification time and length as a fast path and falls back to a
    /// content hash, so touching a file without changing it stays `Clean`.
    #[must_use]
    pub fn check_disk_conflict(&self) -> DiskState {
        let Some(path) = &self.path else {
            return DiskState::Clean;
        };
        let changed_state = || {
            if self.differs_from_saved() {
                DiskState::Conflict
            } else {
                DiskState::ExternallyModified
            }
        };
        let Some(fp) = self.disk else {
            return if path.exists() {
                changed_state()
            } else {
                DiskState::Clean
            };
        };
        let Ok(meta) = fs::metadata(path) else {
            return DiskState::Missing;
        };
        if meta.len() == fp.len && meta.modified().ok() == fp.mtime {
            return DiskState::Clean;
        }
        match fs::read(path) {
            Ok(bytes) if bytes.len() as u64 == fp.len && Fnv1a::hash(&bytes) == fp.hash => {
                DiskState::Clean
            }
            Ok(_) => changed_state(),
            Err(_) => DiskState::Missing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_ending_detection() {
        assert_eq!(LineEnding::detect("a\nb\n"), LineEnding::Lf);
        assert_eq!(LineEnding::detect("a\r\nb\r\n"), LineEnding::CrLf);
        assert_eq!(LineEnding::detect("a\rb\r"), LineEnding::Cr);
        assert_eq!(LineEnding::detect("abc"), LineEnding::Lf);
    }

    #[test]
    fn line_helpers_handle_all_breaks() {
        let d = DocumentText::from("ab\r\ncd\nef");
        assert_eq!(d.line_count(), 3);
        assert_eq!(d.line_end_byte(LineIdx(0)), ByteOffset(2));
        assert_eq!(d.line_start_byte(LineIdx(1)), ByteOffset(4));
        assert_eq!(d.line_text_without_newline(LineIdx(1)), "cd");
        assert_eq!(d.line_end_byte(LineIdx(2)), ByteOffset(9));
        assert_eq!(d.line_col_bytes(ByteOffset(5)), (LineIdx(1), 1));
    }

    #[test]
    fn graphemes_step_over_clusters() {
        // "e" + combining acute, then a family emoji (ZWJ sequence).
        let d = DocumentText::from("e\u{301}👨‍👩‍👧x");
        let g1 = d.next_grapheme(ByteOffset(0));
        assert_eq!(g1, ByteOffset(3));
        let g2 = d.next_grapheme(g1);
        assert_eq!(d.slice_str(g1, g2), "👨‍👩‍👧");
        assert_eq!(d.prev_grapheme(g2), g1);
        assert_eq!(d.prev_grapheme(g1), ByteOffset(0));
        assert_eq!(
            d.next_grapheme(ByteOffset(d.len_bytes())),
            ByteOffset(d.len_bytes())
        );
    }

    #[test]
    fn language_detection() {
        assert_eq!(
            LanguageId::from_path(Path::new("src/main.rs")),
            LanguageId::Rust
        );
        assert_eq!(
            LanguageId::from_path(Path::new("config.mr")),
            LanguageId::Morrow
        );
        assert_eq!(
            LanguageId::from_path(Path::new("README.MD")),
            LanguageId::Markdown
        );
        assert_eq!(
            LanguageId::from_path(Path::new("Cargo.lock")),
            LanguageId::Toml
        );
        assert_eq!(
            LanguageId::from_path(Path::new("notes/Agenda.ORG")),
            LanguageId::Org
        );
        assert_eq!(
            LanguageId::from_path(Path::new("db/schema.sql")),
            LanguageId::Sql
        );
        assert_eq!(LanguageId::Sql.display_name(), "SQL");
        assert_eq!(LanguageId::Org.as_str(), "org");
        assert_eq!(LanguageId::Org.display_name(), "Org");
        assert_eq!(
            LanguageId::from_path(Path::new("x.unknown")),
            LanguageId::Plain
        );
    }

    #[test]
    fn normalize_path_makes_absolute_and_cleans() {
        let cwd = std::env::current_dir().expect("cwd");
        assert_eq!(
            normalize_path(Path::new("a/./b/../c.rs")),
            cwd.join("a/c.rs")
        );
        assert!(normalize_path(Path::new("x.md")).is_absolute());
        #[cfg(unix)]
        {
            assert_eq!(
                normalize_path(Path::new("/tmp/../../etc/./x")),
                PathBuf::from("/etc/x")
            );
            assert_eq!(normalize_path(Path::new("/")), PathBuf::from("/"));
        }
    }

    #[test]
    fn set_path_stores_absolute_paths() {
        let mut d = DocumentText::from("x");
        d.set_path(Some(PathBuf::from("rel/./notes.md")));
        let p = d.path().expect("path");
        assert!(p.is_absolute());
        assert!(p.ends_with("rel/notes.md"));
    }

    #[test]
    fn tree_sitter_chunks_cover_text() {
        let text = "fn main() {}\n".repeat(2000);
        let d = DocumentText::from(text.as_str());
        let mut out = Vec::new();
        let mut b = 0;
        loop {
            let c = d.chunks_for_tree_sitter(b);
            if c.is_empty() {
                break;
            }
            out.extend_from_slice(c);
            b += c.len();
        }
        assert_eq!(out, text.as_bytes());
    }
}
