//! System font discovery and Nerd Font / ligature-aware font resolution.
//!
//! [`discover_system_fonts`] lists installed families through `fc-list`
//! (Linux, and macOS when Fontconfig is installed) and otherwise scans the
//! platform font directories by file name. Both paths are bounded: `fc-list`
//! is killed after [`FC_LIST_TIMEOUT`] and directory scans stop after
//! [`MAX_FONT_FILES`] files. Call it off the UI thread, or use
//! [`discover_system_fonts_async`].
//!
//! [`resolve_mono_family`] and [`resolve_ui_family`] turn a configured
//! family (or `"auto"`) into the family to render with.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use crate::Waker;
use crate::proc;

/// How long `fc-list` may run.
pub const FC_LIST_TIMEOUT: Duration = Duration::from_secs(5);

/// The most font files a directory scan looks at.
pub const MAX_FONT_FILES: usize = 20_000;

/// The family used when no monospace font is known.
pub const FALLBACK_MONO_FAMILY: &str = "ui-monospace";

/// The family used when no UI font is known.
pub const FALLBACK_UI_FAMILY: &str = "system-ui";

/// One installed font family.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FontChoice {
    pub family: String,
    /// Fixed-pitch (monospace, dual-width, or charcell).
    pub is_mono: bool,
    /// A Nerd Fonts patched family with the icon glyphs.
    pub is_nerd_font: bool,
    /// A coding font known to ship programming ligatures.
    pub supports_ligatures: bool,
}

/// Installed font families, sorted by name, plus the best picks.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct SystemFonts {
    /// Fixed-pitch families.
    pub mono: Vec<FontChoice>,
    /// Proportional families.
    pub ui: Vec<FontChoice>,
    /// The best installed Nerd Font for code, such as
    /// `JetBrainsMono Nerd Font`.
    pub preferred_nerd_font: Option<String>,
    /// The best installed coding font, Nerd Font or not.
    pub preferred_mono: Option<String>,
}

/// Coding fonts in order of preference, as lowercase names without spaces.
/// A family matches the first key it starts with.
const CODING_FONTS: &[&str] = &[
    "jetbrainsmono",
    "jetbrains",
    "firacode",
    "cascadiacode",
    "caskaydiacove",
    "cascadiamono",
    "caskaydiamono",
    "iosevka",
    "monaspace",
    "monaspice",
    "geistmono",
    "commitmono",
    "maplemono",
    "maple",
    "victormono",
    "hasklig",
    "0xproto",
    "hack",
    "sourcecodepro",
    "saucecodepro",
    "ibmplexmono",
    "blexmono",
    "ubuntumono",
    "ubuntusansmono",
    "meslo",
    "sfmono",
    "sfnsmono",
    "menlo",
    "dejavusansmono",
    "notosansmono",
    "liberationmono",
    "monaco",
    "consolas",
    "couriernew",
    "courier",
];

/// Coding fonts known to ship programming ligatures. Hack is a fine coding
/// font but has none, so it is only in [`CODING_FONTS`].
const LIGATURE_FONTS: &[&str] = &[
    "jetbrains",
    "firacode",
    "caskaydia",
    "cascadia",
    "iosevka",
    "monaspace",
    "monaspice",
    "victormono",
    "hasklig",
    "maple",
    "geistmono",
    "commitmono",
    "0xproto",
];

/// UI families in order of preference, as lowercase names without spaces.
const UI_FONTS: &[&str] = &[
    "inter",
    "sfprotext",
    "sfprodisplay",
    "sfpro",
    "geist",
    "ibmplexsans",
    "notosans",
    "cantarell",
    "ubuntu",
    "roboto",
    "opensans",
    "segoeui",
    "helveticaneue",
    "helvetica",
    "dejavusans",
    "liberationsans",
    "arial",
];

/// `name` in lowercase with spaces, dashes, and underscores removed.
fn compact(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, ' ' | '-' | '_'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// The lowercase words of `name`.
fn words(name: &str) -> impl Iterator<Item = String> + '_ {
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
}

/// True for Nerd Fonts patched families: `… Nerd Font`, `… Nerd Font Mono`,
/// `… Nerd Font Propo`, and the short `NF`/`NFM`/`NFP` names.
#[must_use]
pub fn is_nerd_font_family(family: &str) -> bool {
    compact(family).contains("nerdfont")
        || words(family).any(|w| matches!(w.as_str(), "nf" | "nfm" | "nfp"))
}

/// True for coding families known to ship programming ligatures (JetBrains
/// Mono, Fira Code, Cascadia Code, Iosevka, Monaspace, Victor Mono, Hasklig,
/// Maple Mono, Geist Mono, Commit Mono, 0xProto), including their Nerd Font
/// builds. `NL` ("no ligatures") variants are excluded.
#[must_use]
pub fn has_coding_ligatures(family: &str) -> bool {
    let key = compact(family);
    let no_ligatures =
        words(family).any(|w| w == "nl") || key.contains("mononl") || key.contains("noligatures");
    !no_ligatures && LIGATURE_FONTS.iter().any(|k| key.starts_with(k))
}

/// True for families whose name says they are fixed-pitch, for directory
/// scans where no spacing metadata is available.
fn looks_monospace(family: &str) -> bool {
    let key = compact(family);
    if words(family).any(|w| matches!(w.as_str(), "nfp" | "propo")) {
        return false;
    }
    [
        "mono", "code", "courier", "consol", "menlo", "monaco", "iosevka", "hack", "hasklig",
        "0xproto", "terminal", "fixed",
    ]
    .iter()
    .any(|k| key.contains(k))
        || words(family).any(|w| matches!(w.as_str(), "nf" | "nfm"))
}

/// Classifies one family.
#[must_use]
pub fn classify_font(family: &str, is_mono: bool) -> FontChoice {
    FontChoice {
        family: family.to_owned(),
        is_mono,
        is_nerd_font: is_nerd_font_family(family),
        supports_ligatures: is_mono && has_coding_ligatures(family),
    }
}

/// The position of the first entry of `prefs` that `family` starts with, or
/// `prefs.len()` when none does.
fn preference_rank(family: &str, prefs: &[&str]) -> usize {
    let key = compact(family);
    prefs
        .iter()
        .position(|k| key.starts_with(k))
        .unwrap_or(prefs.len())
}

/// Symbol-only and icon families never make a text font.
fn is_symbol_family(family: &str) -> bool {
    let key = compact(family);
    [
        "symbols",
        "emoji",
        "awesome",
        "icons",
        "powerline",
        "codicon",
        "devicon",
        "octicon",
        "weathericons",
        "materialdesign",
    ]
    .iter()
    .any(|k| key.contains(k))
}

/// How good a Nerd Font name variant is for an editor grid: the plain
/// `Nerd Font` first, then `Nerd Font Mono`, then the short aliases.
fn nerd_variant_rank(family: &str) -> usize {
    let key = compact(family);
    if key.ends_with("nerdfont") {
        0
    } else if key.ends_with("nerdfontmono") {
        1
    } else {
        2
    }
}

fn compare_names(a: &str, b: &str) -> Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
        .then_with(|| a.cmp(b))
}

fn pick_nerd_font(mono: &[FontChoice]) -> Option<String> {
    mono.iter()
        .filter(|f| f.is_nerd_font && !is_symbol_family(&f.family))
        .filter(|f| !words(&f.family).any(|w| matches!(w.as_str(), "nfp" | "propo")))
        .min_by(|a, b| {
            preference_rank(&a.family, CODING_FONTS)
                .cmp(&preference_rank(&b.family, CODING_FONTS))
                .then_with(|| nerd_variant_rank(&a.family).cmp(&nerd_variant_rank(&b.family)))
                .then_with(|| compare_names(&a.family, &b.family))
        })
        .map(|f| f.family.clone())
}

fn pick_mono(mono: &[FontChoice]) -> Option<String> {
    mono.iter()
        .filter(|f| !is_symbol_family(&f.family))
        .filter(|f| !words(&f.family).any(|w| matches!(w.as_str(), "nfp" | "propo")))
        .min_by(|a, b| {
            preference_rank(&a.family, CODING_FONTS)
                .cmp(&preference_rank(&b.family, CODING_FONTS))
                // The same design without the Nerd Font patch first.
                .then_with(|| a.is_nerd_font.cmp(&b.is_nerd_font))
                .then_with(|| nerd_variant_rank(&a.family).cmp(&nerd_variant_rank(&b.family)))
                // Ligature builds before `NL` builds.
                .then_with(|| b.supports_ligatures.cmp(&a.supports_ligatures))
                .then_with(|| compare_names(&a.family, &b.family))
        })
        .map(|f| f.family.clone())
}

impl SystemFonts {
    /// Builds the lists and picks from `(family, is_mono)` pairs; duplicates
    /// are merged (fixed-pitch wins).
    #[must_use]
    pub fn from_families<I, S>(families: I) -> Self
    where
        I: IntoIterator<Item = (S, bool)>,
        S: AsRef<str>,
    {
        let mut seen: BTreeMap<String, (String, bool)> = BTreeMap::new();
        for (family, is_mono) in families {
            let family = family.as_ref().trim();
            if family.is_empty() || family.starts_with('.') {
                continue;
            }
            seen.entry(family.to_lowercase())
                .and_modify(|e| e.1 |= is_mono)
                .or_insert_with(|| (family.to_owned(), is_mono));
        }
        let (mono, ui): (Vec<FontChoice>, Vec<FontChoice>) = seen
            .into_values()
            .map(|(family, is_mono)| classify_font(&family, is_mono))
            .partition(|f| f.is_mono);
        let preferred_nerd_font = pick_nerd_font(&mono);
        let preferred_mono = pick_mono(&mono);
        Self {
            mono,
            ui,
            preferred_nerd_font,
            preferred_mono,
        }
    }

    /// True when `family` is installed (case-insensitive).
    #[must_use]
    pub fn contains(&self, family: &str) -> bool {
        self.mono
            .iter()
            .chain(&self.ui)
            .any(|f| f.family.eq_ignore_ascii_case(family))
    }
}

/// Unescapes Fontconfig's `\-`, `\,`, `\:`, and `\\`.
fn fc_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Splits on `sep` where it is not escaped with a backslash.
fn split_unescaped(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == sep {
            parts.push(&s[start..i]);
            start = i + c.len_utf8();
        }
    }
    parts.push(&s[start..]);
    parts
}

/// Parses `fc-list : family spacing` output (`Family,Alias:spacing=100`).
/// Spacing 90 (dual), 100 (mono), and 110 (charcell) count as fixed-pitch.
/// Of a line's aliases, a `Nerd Font` name wins, then the first one.
#[must_use]
pub fn parse_fc_list(output: &str) -> SystemFonts {
    let families = output.lines().filter_map(|line| {
        let mut fields = split_unescaped(line.trim(), ':').into_iter();
        let names = fields.next()?;
        let spacing = fields
            .filter_map(|f| f.trim().strip_prefix("spacing="))
            .filter_map(|v| v.trim().parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        let aliases: Vec<String> = split_unescaped(names, ',')
            .into_iter()
            .map(fc_unescape)
            .map(|a| a.trim().to_owned())
            .filter(|a| !a.is_empty())
            .collect();
        let family = aliases
            .iter()
            .filter(|a| compact(a).contains("nerdfont"))
            .min_by(|a, b| compare_names(a, b))
            .or_else(|| aliases.first())?
            .clone();
        Some((family, spacing >= 90))
    });
    SystemFonts::from_families(families)
}

/// Known families whose file names do not split cleanly, keyed by compact
/// file stem prefix.
const FILE_FAMILIES: &[(&str, &str)] = &[
    ("jetbrainsmononl", "JetBrains Mono NL"),
    ("jetbrainsmono", "JetBrains Mono"),
    ("firacode", "Fira Code"),
    ("firamono", "Fira Mono"),
    ("cascadiacode", "Cascadia Code"),
    ("cascadiamono", "Cascadia Mono"),
    ("sfmono", "SF Mono"),
    ("sfnsmono", "SF Mono"),
    ("sfpro", "SF Pro"),
    ("sfns", "SF Pro"),
    ("ibmplexmono", "IBM Plex Mono"),
    ("ibmplexsans", "IBM Plex Sans"),
    ("sourcecodepro", "Source Code Pro"),
    ("geistmono", "Geist Mono"),
    ("commitmono", "Commit Mono"),
    ("maplemono", "Maple Mono"),
    ("victormono", "Victor Mono"),
    ("dejavusansmono", "DejaVu Sans Mono"),
    ("dejavusans", "DejaVu Sans"),
    ("notosansmono", "Noto Sans Mono"),
    ("notosans", "Noto Sans"),
    ("liberationmono", "Liberation Mono"),
    ("liberationsans", "Liberation Sans"),
    ("ubuntumono", "Ubuntu Mono"),
    ("helveticaneue", "Helvetica Neue"),
];

/// Splits `CamelCase` into words: `MesloLGS` stays, `CaskaydiaCove` becomes
/// `Caskaydia Cove`.
fn split_camel(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).map(|p| chars[p]);
        let next = chars.get(i + 1).copied();
        let boundary = match prev {
            Some(p) if c.is_uppercase() => {
                p.is_lowercase() || (p.is_uppercase() && next.is_some_and(char::is_lowercase))
            }
            _ => false,
        };
        if boundary && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// A family name guessed from a font file name, such as
/// `JetBrainsMonoNerdFont-Regular.ttf` → `JetBrainsMono Nerd Font`.
#[must_use]
pub fn family_from_font_file(file_name: &str) -> Option<String> {
    let stem = Path::new(file_name).file_stem()?.to_str()?;
    // `Family-Style` or `Family_Style`; keep names that are all family.
    let base = stem
        .split_once('-')
        .map_or(stem, |(b, _)| b)
        .trim_end_matches(['_', ' ']);
    let base = base.split_once('_').map_or(base, |(b, _)| b).trim();
    if base.is_empty() {
        return None;
    }
    if base.contains(' ') {
        return Some(base.to_owned());
    }
    // Nerd Fonts files: `<Base>NerdFont<Variant>`. ASCII lowercasing keeps
    // byte offsets, so `pos` indexes `base` too.
    let lower = base.to_ascii_lowercase();
    if let Some(pos) = lower.find("nerdfont").filter(|p| *p > 0) {
        let variant = match &lower[pos + "nerdfont".len()..] {
            "mono" => " Mono",
            "propo" => " Propo",
            _ => "",
        };
        return Some(format!("{} Nerd Font{variant}", &base[..pos]));
    }
    let key = compact(base);
    if let Some((_, family)) = FILE_FAMILIES.iter().find(|(k, _)| key.starts_with(k)) {
        return Some((*family).to_owned());
    }
    Some(split_camel(base))
}

fn is_font_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "ttf" | "otf" | "ttc" | "otc" | "dfont"
        )
    })
}

/// Font families named by the font files under `dirs`, scanned at most four
/// levels deep and [`MAX_FONT_FILES`] files in total.
#[must_use]
pub fn scan_font_dirs(dirs: &[PathBuf]) -> SystemFonts {
    let mut families = Vec::new();
    let mut seen_files = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = dirs.iter().map(|d| (d.clone(), 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if seen_files >= MAX_FONT_FILES {
                return SystemFonts::from_families(families);
            }
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if depth < 4 {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            seen_files += 1;
            if !is_font_file(&path) {
                continue;
            }
            if let Some(family) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(family_from_font_file)
            {
                let mono = looks_monospace(&family);
                families.push((family, mono));
            }
        }
    }
    SystemFonts::from_families(families)
}

/// The platform's font directories.
fn font_dirs() -> Vec<PathBuf> {
    let home = dirs::home_dir();
    let mut out = Vec::new();
    if cfg!(target_os = "macos") {
        out.extend(["/System/Library/Fonts", "/Library/Fonts"].map(PathBuf::from));
        out.extend(home.iter().map(|h| h.join("Library/Fonts")));
    } else if cfg!(windows) {
        out.push(PathBuf::from(r"C:\Windows\Fonts"));
        out.extend(dirs::data_local_dir().map(|d| d.join(r"Microsoft\Windows\Fonts")));
    } else {
        out.extend(["/usr/share/fonts", "/usr/local/share/fonts"].map(PathBuf::from));
        out.extend(dirs::data_dir().map(|d| d.join("fonts")));
        out.extend(home.iter().map(|h| h.join(".fonts")));
    }
    out
}

/// `fc-list : family spacing`, or `None` when Fontconfig is missing, fails,
/// or lists nothing.
fn fc_list_fonts() -> Option<SystemFonts> {
    let mut cmd = Command::new("fc-list");
    cmd.args([":", "family", "spacing"]);
    let out = proc::run(cmd, None, Some(FC_LIST_TIMEOUT)).ok()?;
    if !out.status.success() {
        return None;
    }
    let fonts = parse_fc_list(&String::from_utf8_lossy(&out.stdout));
    (!fonts.mono.is_empty() || !fonts.ui.is_empty()).then_some(fonts)
}

/// Installed font families: from `fc-list` when it is available, otherwise
/// from the platform font directories. Never fails; an empty result makes
/// the resolvers fall back to [`FALLBACK_MONO_FAMILY`] and
/// [`FALLBACK_UI_FAMILY`].
#[must_use]
pub fn discover_system_fonts() -> SystemFonts {
    fc_list_fonts().unwrap_or_else(|| scan_font_dirs(&font_dirs()))
}

/// Runs [`discover_system_fonts`] on a background thread. The result
/// arrives on the returned channel, and `waker` runs once it is there.
#[must_use]
pub fn discover_system_fonts_async(waker: Option<Waker>) -> Receiver<SystemFonts> {
    let (tx, rx) = mpsc::channel();
    // When no thread starts, `tx` is dropped and the receiver reports a
    // disconnect instead of hanging.
    let _ = thread::Builder::new()
        .name("zeile-fonts".to_owned())
        .spawn(move || {
            let _ = tx.send(discover_system_fonts());
            if let Some(w) = waker {
                w();
            }
        });
    rx
}

fn is_auto(configured: &str) -> bool {
    let c = configured.trim();
    c.is_empty() || c.eq_ignore_ascii_case("auto")
}

/// The editor font family. An explicit `configured` family is returned as
/// given. For `"auto"` (or empty): the best installed Nerd Font when
/// `nerd_font` is on and one is installed, else the best installed coding
/// font, else [`FALLBACK_MONO_FAMILY`].
#[must_use]
pub fn resolve_mono_family(configured: &str, nerd_font: bool, fonts: &SystemFonts) -> String {
    if !is_auto(configured) {
        return configured.trim().to_owned();
    }
    nerd_font
        .then(|| fonts.preferred_nerd_font.clone())
        .flatten()
        .or_else(|| fonts.preferred_mono.clone())
        .unwrap_or_else(|| FALLBACK_MONO_FAMILY.to_owned())
}

/// The interface font family. An explicit `configured` family is returned
/// as given; `"auto"` (or empty) picks the best installed UI family (Inter,
/// SF Pro, Geist, IBM Plex Sans, Noto Sans, Cantarell, …), else
/// [`FALLBACK_UI_FAMILY`].
#[must_use]
pub fn resolve_ui_family(configured: &str, fonts: &SystemFonts) -> String {
    if !is_auto(configured) {
        return configured.trim().to_owned();
    }
    fonts
        .ui
        .iter()
        .filter(|f| !f.is_nerd_font && !is_symbol_family(&f.family))
        .map(|f| (preference_rank(&f.family, UI_FONTS), f))
        .filter(|(rank, _)| *rank < UI_FONTS.len())
        .min_by(|(ra, a), (rb, b)| ra.cmp(rb).then_with(|| compare_names(&a.family, &b.family)))
        .map_or_else(|| FALLBACK_UI_FAMILY.to_owned(), |(_, f)| f.family.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FC_SAMPLE: &str = "\
JetBrainsMono Nerd Font,JetBrainsMono NF:spacing=100
JetBrainsMono Nerd Font Mono,JetBrainsMono NFM:spacing=100
JetBrainsMono Nerd Font Propo,JetBrainsMono NFP:
JetBrains Mono:spacing=100
JetBrains Mono,JetBrains Mono ExtraBold:spacing=100
Hack Nerd Font:spacing=100
Symbols Nerd Font Mono:spacing=100
DejaVu Sans Mono:spacing=100
DejaVu Sans:
Inter,Inter Display:
Noto Color Emoji:
Cantarell:
Fira Code:spacing=90
Odd\\-Name\\,Inc:
";

    #[test]
    fn classifies_nerd_fonts() {
        for name in [
            "JetBrainsMono Nerd Font",
            "JetBrainsMono Nerd Font Mono",
            "FiraCode Nerd Font Propo",
            "Hack NF",
            "CaskaydiaCove NFM",
            "Iosevka NFP",
            "Symbols Nerd Font",
        ] {
            assert!(is_nerd_font_family(name), "{name}");
        }
        for name in [
            "JetBrains Mono",
            "Inferno",
            "Confortaa",
            "Fira Code",
            "NFL Sans",
            "Sans Serif",
        ] {
            assert!(!is_nerd_font_family(name), "{name}");
        }
    }

    #[test]
    fn classifies_ligature_fonts() {
        for name in [
            "JetBrains Mono",
            "JetBrainsMono Nerd Font",
            "Fira Code",
            "FiraCode Nerd Font Mono",
            "Cascadia Code",
            "CaskaydiaCove Nerd Font",
            "Iosevka Term",
            "Monaspace Neon",
            "Victor Mono",
            "Hasklig",
            "Maple Mono",
            "Geist Mono",
            "Commit Mono",
            "0xProto",
        ] {
            assert!(has_coding_ligatures(name), "{name}");
        }
        for name in [
            "JetBrains Mono NL",
            "JetBrainsMonoNL Nerd Font",
            "Hack",
            "Hack Nerd Font",
            "DejaVu Sans Mono",
            "Menlo",
            "Inter",
        ] {
            assert!(!has_coding_ligatures(name), "{name}");
        }
        let c = classify_font("FiraCode Nerd Font", true);
        assert!(c.is_mono && c.is_nerd_font && c.supports_ligatures);
        assert!(!classify_font("Fira Code", false).supports_ligatures);
    }

    #[test]
    fn parses_fc_list_output() {
        let fonts = parse_fc_list(FC_SAMPLE);
        let mono: Vec<&str> = fonts.mono.iter().map(|f| f.family.as_str()).collect();
        assert!(mono.contains(&"JetBrainsMono Nerd Font"), "{mono:?}");
        assert!(mono.contains(&"JetBrainsMono Nerd Font Mono"), "{mono:?}");
        assert!(
            mono.contains(&"Fira Code"),
            "dual spacing is mono: {mono:?}"
        );
        assert_eq!(
            mono.iter().filter(|f| **f == "JetBrains Mono").count(),
            1,
            "duplicates merge"
        );
        let ui: Vec<&str> = fonts.ui.iter().map(|f| f.family.as_str()).collect();
        assert!(ui.contains(&"JetBrainsMono Nerd Font Propo"), "{ui:?}");
        assert!(ui.contains(&"Inter"), "{ui:?}");
        assert!(ui.contains(&"Odd-Name,Inc"), "escapes: {ui:?}");
        assert_eq!(
            fonts.preferred_nerd_font.as_deref(),
            Some("JetBrainsMono Nerd Font")
        );
        assert_eq!(fonts.preferred_mono.as_deref(), Some("JetBrains Mono"));
        assert!(fonts.contains("inter"));
        assert!(parse_fc_list("").mono.is_empty());
    }

    #[test]
    fn auto_resolution_with_and_without_nerd_fonts() {
        let fonts = parse_fc_list(FC_SAMPLE);
        assert_eq!(
            resolve_mono_family("auto", true, &fonts),
            "JetBrainsMono Nerd Font"
        );
        assert_eq!(resolve_mono_family("", false, &fonts), "JetBrains Mono");
        assert_eq!(
            resolve_mono_family("  Iosevka Term ", true, &fonts),
            "Iosevka Term",
            "explicit families are kept even when not installed"
        );
        assert_eq!(
            resolve_mono_family("AUTO", true, &fonts),
            "JetBrainsMono Nerd Font"
        );

        let plain = SystemFonts::from_families([("DejaVu Sans Mono", true), ("Fira Code", true)]);
        assert_eq!(plain.preferred_nerd_font, None);
        assert_eq!(resolve_mono_family("auto", true, &plain), "Fira Code");

        let only_nerd = SystemFonts::from_families([
            ("Hack Nerd Font", true),
            ("Symbols Nerd Font Mono", true),
            ("DejaVu Sans Mono", true),
        ]);
        assert_eq!(
            resolve_mono_family("auto", true, &only_nerd),
            "Hack Nerd Font"
        );
        assert_eq!(
            resolve_mono_family("auto", false, &only_nerd),
            "Hack Nerd Font",
            "a patched coding font still beats a generic one"
        );

        let empty = SystemFonts::default();
        assert_eq!(
            resolve_mono_family("auto", true, &empty),
            FALLBACK_MONO_FAMILY
        );
        assert_eq!(resolve_ui_family("auto", &empty), FALLBACK_UI_FAMILY);
        assert_eq!(resolve_ui_family("auto", &fonts), "Inter");
        assert_eq!(resolve_ui_family("Comic Neue", &fonts), "Comic Neue");
        let ui = SystemFonts::from_families([("Noto Color Emoji", false), ("Cantarell", false)]);
        assert_eq!(resolve_ui_family("", &ui), "Cantarell");
    }

    #[test]
    fn families_from_font_file_names() {
        let cases = [
            (
                "JetBrainsMonoNerdFont-Regular.ttf",
                "JetBrainsMono Nerd Font",
            ),
            (
                "JetBrainsMonoNerdFontMono-Bold.ttf",
                "JetBrainsMono Nerd Font Mono",
            ),
            (
                "FiraCodeNerdFontPropo-Light.ttf",
                "FiraCode Nerd Font Propo",
            ),
            ("JetBrainsMono-Regular.ttf", "JetBrains Mono"),
            ("JetBrainsMonoNL-Italic.ttf", "JetBrains Mono NL"),
            ("SFMono-Regular.otf", "SF Mono"),
            ("Menlo.ttc", "Menlo"),
            ("Courier New.ttf", "Courier New"),
            ("CaskaydiaCove-Regular.ttf", "Caskaydia Cove"),
            ("Inter_18pt-Regular.ttf", "Inter"),
        ];
        for (file, family) in cases {
            assert_eq!(
                family_from_font_file(file).as_deref(),
                Some(family),
                "{file}"
            );
        }
        assert!(looks_monospace("JetBrains Mono"));
        assert!(looks_monospace("Menlo"));
        assert!(!looks_monospace("FiraCode Nerd Font Propo"));
        assert!(!looks_monospace("Inter"));
    }

    #[test]
    fn scans_font_directories() {
        let dir = crate::test_support::TempDir::new("fonts");
        for f in [
            "nerd/JetBrainsMonoNerdFont-Regular.ttf",
            "nerd/JetBrainsMonoNerdFont-Bold.ttf",
            "Inter-Regular.otf",
            "readme.txt",
        ] {
            dir.write(f, "");
        }
        let fonts = scan_font_dirs(&[dir.path().to_path_buf(), dir.path().join("missing")]);
        assert_eq!(
            fonts
                .mono
                .iter()
                .map(|f| f.family.as_str())
                .collect::<Vec<_>>(),
            vec!["JetBrainsMono Nerd Font"]
        );
        assert_eq!(fonts.ui.len(), 1);
        assert_eq!(
            fonts.preferred_nerd_font.as_deref(),
            Some("JetBrainsMono Nerd Font")
        );
    }

    #[test]
    fn discovery_never_panics() {
        let fonts = discover_system_fonts();
        let mono = resolve_mono_family("auto", true, &fonts);
        assert!(!mono.is_empty());
        let rx = discover_system_fonts_async(None);
        let async_fonts = rx.recv_timeout(Duration::from_secs(30)).expect("fonts");
        assert_eq!(async_fonts.mono.len(), fonts.mono.len());
    }
}
