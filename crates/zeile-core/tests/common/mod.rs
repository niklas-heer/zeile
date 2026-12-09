//! Shared helpers for zeile-core integration tests.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use zeile_core::{CommandOutcome, KeyInput, Workspace};

/// Small deterministic xorshift RNG so property tests need no extra crates
/// and every failure reproduces from its seed.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Uniform in `0..n` (n > 0).
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Text atoms mixing ASCII, CJK, emoji (incl. ZWJ), combining marks, tabs.
pub const ATOMS: &[&str] = &[
    "a",
    "b",
    "z",
    " ",
    "\t",
    "\n",
    "日",
    "本",
    "é",
    "e\u{301}",
    "👍",
    "👨‍👩‍👧",
    "_",
    "(",
    ")",
];

pub fn random_text(rng: &mut Rng, max_atoms: usize, atoms: &[&str]) -> String {
    let n = rng.below(max_atoms + 1);
    (0..n).map(|_| *rng.pick(atoms)).collect()
}

pub fn char_boundaries(s: &str) -> Vec<usize> {
    s.char_indices().map(|(i, _)| i).chain([s.len()]).collect()
}

/// Feeds keys in a compact notation: literal characters, plus `<name>` for
/// named keys or modifiers (`<esc>`, `<ret>`, `<space>`, `<C-s>`, `<A-;>`).
pub fn feed(ws: &mut Workspace, keys: &str) -> Vec<CommandOutcome> {
    let mut out = Vec::new();
    let mut chars = keys.chars();
    while let Some(c) = chars.next() {
        let key = if c == '<' {
            let name: String = chars.by_ref().take_while(|c| *c != '>').collect();
            KeyInput::parse(&name).unwrap_or_else(|e| panic!("bad key <{name}>: {e}"))
        } else {
            KeyInput::char(c)
        };
        out.push(ws.handle_key(key));
    }
    out
}

pub fn text(ws: &Workspace) -> String {
    ws.active_text().expect("text buffer").to_string()
}

/// `(anchor, head)` of every range in the active pane.
pub fn sel(ws: &Workspace) -> Vec<(usize, usize)> {
    ws.selections()
        .ranges()
        .iter()
        .map(|r| (r.anchor.0, r.head.0))
        .collect()
}

/// A temporary directory removed on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let p =
            std::env::temp_dir().join(format!("zeile-core-{name}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&p).expect("create temp dir");
        Self(p)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn entries(&self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(&self.0)
            .expect("read dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
