//! The v0.4 workbench behind the five dogfooded Morrow plugins: the PTY terminal drawer,
//! multi-project switching, agent tasks and live follow, local Wrapped stats, plugin
//! management, and the live Omarchy theme.
//!
//! Plugins only see this state through the public [`HostSnapshot`] payloads
//! (`terminal_snapshot_json`, `projects_json`, `agent_activity_json`, `stats`,
//! `plugins_registry_json`) and change it only through the public `QueuedWrite`s
//! (`TerminalOpen`, `TerminalSend`, `SwitchProject`, `AgentControl`, `PluginManage`).
//! The editor's own commands and buttons drive the same paths a third-party plugin would.
//!
//! [`HostSnapshot`]: zeile_plugin_host::HostSnapshot

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use zeile_core::{BufferId, Severity};
use zeile_display::CalendarDate;
use zeile_plugin_host::{PluginBrokerPolicy, empty_stats_json};
use zeile_protocol::{
    AgentActivity, PluginRegistryEntry, ProjectInfo as ProtoProject, STATS_PERIODS, StatAmount,
    StatsInfo, TerminalError, TerminalLine as ProtoLine, TerminalSnapshot as ProtoTerminal,
};
use zeile_services::{
    AgentActivitySnapshot, AgentEdit, AgentTask, InstalledExtension, OmarchyTheme, ProjectInfo,
    StatsPeriod, StatsStore, TerminalSession, TerminalSnapshot, WrappedReport,
};
use zeile_ui_rune::{
    AgentFollowBanner, TerminalDrawer, TerminalDrawerError, TerminalDrawerLine,
    TerminalDrawerSnapshot, TerminalSpan,
};

use crate::controller::Controller;
use crate::plugins::Part;

/// Payload caps of the public ABI (see `zeile-protocol::abi`).
pub(crate) const MAX_TASKS: usize = 50;
pub(crate) const MAX_EDITS_PER_TASK: usize = 20;
pub(crate) const MAX_LOGS_PER_TASK: usize = 40;
pub(crate) const MAX_TERMINAL_LINES: usize = 500;
pub(crate) const MAX_TERMINAL_ERRORS: usize = 100;

/// Seconds between Omarchy theme generation checks.
const OMARCHY_INTERVAL: f64 = 2.0;
/// Seconds between activity heartbeats.
const HEARTBEAT_INTERVAL: f64 = 60.0;
/// Input older than this does not count as active time.
const IDLE_AFTER: Duration = Duration::from_secs(120);
/// Seconds between terminal snapshots while output streams.
const TERMINAL_POLL: f64 = 0.1;
/// Recomputed Wrapped stats are reused this long while new events keep arriving.
const STATS_REFRESH: Duration = Duration::from_secs(3);
/// Lines highlighted around a followed edit.
const MAX_HIGHLIGHT: usize = 40;
/// Terminal size used for new PTYs (the drawer is ~9 lines tall but keeps scrollback).
const PTY_COLS: u16 = 120;
const PTY_ROWS: u16 = 30;

/// The built-in plugins and keymap homes as `(name, kind)` registry entries.
pub(crate) fn builtin_extensions() -> Vec<(&'static str, &'static str)> {
    zeile_protocol::BUILTIN_PLUGINS
        .iter()
        .map(|(n, _)| (*n, "plugin"))
        .chain(
            zeile_protocol::BUILTIN_KEYMAP_PRESETS
                .iter()
                .map(|(n, _)| (*n, "keymap")),
        )
        .collect()
}

/// Unix milliseconds now.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The calendar date at `unix_secs` in the local time zone (see [`local_utc_offset_secs`]).
pub(crate) fn local_date_at(unix_secs: i64) -> CalendarDate {
    CalendarDate::from_days((unix_secs + local_utc_offset_secs()).div_euclid(86_400))
}

/// Today's date in the local time zone.
pub(crate) fn local_today() -> CalendarDate {
    local_date_at(i64::try_from(now_ms() / 1000).unwrap_or(0))
}

/// The local UTC offset in seconds, from `TZ` (`UTC+2`, `+02:00`, a POSIX
/// `CET-1CEST,M3.5.0,M10.5.0/3` rule, or a zone name like `Europe/Berlin`) or
/// `/etc/localtime` (a TZif file, including slim v2+ files). 0 when unknown.
pub(crate) fn local_utc_offset_secs() -> i64 {
    let now = i64::try_from(now_ms() / 1000).unwrap_or(0);
    let zone_file = |p: &Path| std::fs::read(p).ok().and_then(|b| tzif_offset(&b, now));
    if let Ok(tz) = std::env::var("TZ") {
        let name = tz.trim().trim_start_matches(':');
        if name.contains(',')
            && let Some(secs) = posix_tz_offset_at(name, now)
        {
            return secs;
        }
        if let Some(secs) = parse_tz_offset(name) {
            return secs;
        }
        if !name.is_empty() && !name.split('/').any(|c| c == "..") {
            let path = if name.starts_with('/') {
                PathBuf::from(name)
            } else {
                Path::new("/usr/share/zoneinfo").join(name)
            };
            if let Some(secs) = zone_file(&path) {
                return secs;
            }
        }
    }
    zone_file(Path::new("/etc/localtime")).unwrap_or(0)
}

/// `UTC`, `UTC+2`, `GMT-05:30`, `+02:00`, `-0530`, or a POSIX `CET-1CEST`-style rule's
/// standard offset (POSIX counts hours west of UTC). `None` for zone names like
/// `Europe/Berlin`.
pub(crate) fn parse_tz_offset(tz: &str) -> Option<i64> {
    let tz = tz.trim().trim_start_matches(':');
    if tz.is_empty() || tz.contains('/') {
        return None;
    }
    if ["UTC", "GMT", "Z"]
        .iter()
        .any(|z| tz.eq_ignore_ascii_case(z))
    {
        return Some(0);
    }
    let parse_hm = |s: &str| -> Option<i64> {
        let (h, m) = match s.split_once(':') {
            Some(hm) => hm,
            None if s.len() == 4 => s.split_at(2),
            None => (s, "0"),
        };
        let h: i64 = h.parse().ok()?;
        let m: i64 = m.parse().ok()?;
        (h <= 14 && m < 60).then_some(h * 3600 + m * 60)
    };
    let signed = |s: &str| -> Option<i64> {
        let (sign, rest) = match s.as_bytes().first()? {
            b'+' => (1, &s[1..]),
            b'-' => (-1, &s[1..]),
            _ => return None,
        };
        parse_hm(rest).map(|v| sign * v)
    };
    for prefix in ["UTC", "GMT", ""] {
        if let Some(rest) = tz.strip_prefix(prefix)
            && let Some(v) = signed(rest)
        {
            return Some(v);
        }
    }
    let name_len = tz.chars().take_while(char::is_ascii_alphabetic).count();
    if name_len < 3 {
        return None;
    }
    let rest = &tz[name_len..];
    let end = rest
        .char_indices()
        .find(|(i, c)| !(c.is_ascii_digit() || *c == ':' || (*i == 0 && (*c == '+' || *c == '-'))))
        .map_or(rest.len(), |(i, _)| i);
    let num = &rest[..end];
    let (sign, digits) = match num.as_bytes().first()? {
        b'-' => (1, &num[1..]),
        b'+' => (-1, &num[1..]),
        _ => (-1, num),
    };
    parse_hm(digits).map(|v| v * sign)
}

/// One TZif data block: transition times, their type indices, and the types' UT
/// offsets.
struct TzifBlock {
    times: Vec<i64>,
    indices: Vec<u8>,
    offsets: Vec<i64>,
    /// Byte offset just past the block.
    end: usize,
}

/// Reads the header at `at` and the data block after it, with `time_size`-byte
/// transition times (4 in the v1 block, 8 in the v2+ block). Bounded by the input.
fn tzif_block(b: &[u8], at: usize, time_size: usize) -> Option<TzifBlock> {
    if b.get(at..at.checked_add(4)?)? != b"TZif" {
        return None;
    }
    let count = |field: usize| -> Option<usize> {
        let i = at.checked_add(20 + field * 4)?;
        let s = b.get(i..i + 4)?;
        usize::try_from(u32::from_be_bytes([s[0], s[1], s[2], s[3]])).ok()
    };
    let (isutcnt, isstdcnt, leapcnt) = (count(0)?, count(1)?, count(2)?);
    let (timecnt, typecnt, charcnt) = (count(3)?, count(4)?, count(5)?);
    let times_at = at.checked_add(44)?;
    let idx_at = times_at.checked_add(timecnt.checked_mul(time_size)?)?;
    let types_at = idx_at.checked_add(timecnt)?;
    let end = types_at
        .checked_add(typecnt.checked_mul(6)?)?
        .checked_add(charcnt)?
        .checked_add(leapcnt.checked_mul(time_size + 4)?)?
        .checked_add(isstdcnt)?
        .checked_add(isutcnt)?;
    if end > b.len() {
        return None;
    }
    let time = |i: usize| -> i64 {
        let s = &b[times_at + i * time_size..times_at + (i + 1) * time_size];
        if time_size == 8 {
            i64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
        } else {
            i64::from(i32::from_be_bytes([s[0], s[1], s[2], s[3]]))
        }
    };
    let offset = |i: usize| -> i64 {
        let s = &b[types_at + i * 6..types_at + i * 6 + 4];
        i64::from(i32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    };
    Some(TzifBlock {
        times: (0..timecnt).map(time).collect(),
        indices: b[idx_at..types_at].to_vec(),
        offsets: (0..typecnt).map(offset).collect(),
        end,
    })
}

/// The UT offset in effect at `now` (Unix seconds) from a TZif file of any version.
///
/// Version 2+ files are read from their 64-bit block. After the last transition (and
/// in slim files, which may list none) the footer's POSIX TZ rule decides, so DST is
/// right without the pre-computed transitions fat files carry.
pub(crate) fn tzif_offset(b: &[u8], now: i64) -> Option<i64> {
    let v1 = tzif_block(b, 0, 4)?;
    let version = *b.get(4)?;
    let (block, footer) = if version >= b'2' {
        let v2 = tzif_block(b, v1.end, 8)?;
        let footer = b
            .get(v2.end..)
            .and_then(|rest| rest.strip_prefix(b"\n"))
            .and_then(|rest| rest.split(|&c| c == b'\n').next())
            .and_then(|rule| std::str::from_utf8(rule).ok())
            .filter(|rule| !rule.is_empty())
            .map(str::to_owned);
        (v2, footer)
    } else {
        (v1, None)
    };
    let past_last = block.times.last().is_none_or(|&t| now >= t);
    if past_last
        && let Some(rule) = &footer
        && let Some(off) = posix_tz_offset_at(rule, now)
    {
        return Some(off);
    }
    let current = block
        .times
        .iter()
        .rposition(|&t| t <= now)
        .and_then(|i| block.indices.get(i))
        .map_or(0, |&i| usize::from(i));
    block
        .offsets
        .get(current)
        .or_else(|| block.offsets.first())
        .copied()
}

/// Days from 1970-01-01 to `y-m-d` (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil year of Unix day `days`.
fn year_of_days(days: i64) -> i64 {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    yoe + era * 400 + i64::from(mp >= 10)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

/// A POSIX TZ transition date: `Jn`, `n`, or `Mm.w.d`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TzDate {
    Julian1(i64),
    Julian0(i64),
    Month { m: i64, w: i64, d: i64 },
}

impl TzDate {
    /// The Unix day this rule names in year `y`.
    fn day_in(self, y: i64) -> i64 {
        let jan1 = days_from_civil(y, 1, 1);
        match self {
            Self::Julian1(n) => jan1 + n - 1 + i64::from(is_leap(y) && n >= 60),
            Self::Julian0(n) => jan1 + n,
            Self::Month { m, w, d } => {
                let first = days_from_civil(y, m, 1);
                let next = if m == 12 {
                    days_from_civil(y + 1, 1, 1)
                } else {
                    days_from_civil(y, m + 1, 1)
                };
                // 1970-01-01 was a Thursday (4).
                let weekday = (first + 4).rem_euclid(7);
                let mut day = first + (d - weekday).rem_euclid(7) + (w - 1) * 7;
                while day >= next {
                    day -= 7;
                }
                day
            }
        }
    }
}

/// A small cursor over a POSIX TZ string.
struct TzCursor<'a> {
    s: &'a [u8],
    i: usize,
}

impl TzCursor<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        let hit = self.peek() == Some(c);
        if hit {
            self.i += 1;
        }
        hit
    }

    fn number(&mut self) -> Option<i64> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        let digits = std::str::from_utf8(self.s.get(start..self.i)?).ok()?;
        if digits.is_empty() || digits.len() > 3 {
            return None;
        }
        digits.parse().ok()
    }

    /// A zone abbreviation: three or more letters, or `<...>` quoted.
    fn name(&mut self) -> Option<()> {
        if self.eat(b'<') {
            while self.peek()? != b'>' {
                self.i += 1;
            }
            self.i += 1;
            return Some(());
        }
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        (self.i - start >= 3).then_some(())
    }

    /// `[+-]hh[:mm[:ss]]` in seconds.
    fn hms(&mut self) -> Option<i64> {
        let sign = if self.eat(b'-') {
            -1
        } else {
            self.eat(b'+');
            1
        };
        let h = self.number()?;
        let m = if self.eat(b':') { self.number()? } else { 0 };
        let sec = if self.eat(b':') { self.number()? } else { 0 };
        (h <= 167 && m < 60 && sec < 60).then_some(sign * (h * 3600 + m * 60 + sec))
    }

    /// A transition date and its local time (default 02:00).
    fn rule(&mut self) -> Option<(TzDate, i64)> {
        let date =
            if self.eat(b'J') {
                let n = self.number()?;
                (1..=365).contains(&n).then_some(TzDate::Julian1(n))?
            } else if self.eat(b'M') {
                let m = self.number()?;
                self.eat(b'.').then_some(())?;
                let w = self.number()?;
                self.eat(b'.').then_some(())?;
                let d = self.number()?;
                ((1..=12).contains(&m) && (1..=5).contains(&w) && d <= 6)
                    .then_some(TzDate::Month { m, w, d })?
            } else {
                let n = self.number()?;
                (n <= 365).then_some(TzDate::Julian0(n))?
            };
        let time = if self.eat(b'/') { self.hms()? } else { 7200 };
        Some((date, time))
    }
}

/// The UT offset at `now` under a POSIX TZ rule such as `CET-1CEST,M3.5.0,M10.5.0/3`
/// (offsets count hours west of UTC). `None` when the rule does not parse.
pub(crate) fn posix_tz_offset_at(rule: &str, now: i64) -> Option<i64> {
    let mut c = TzCursor {
        s: rule.trim().as_bytes(),
        i: 0,
    };
    c.name()?;
    let std_off = -c.hms()?;
    if c.peek().is_none() {
        return Some(std_off);
    }
    c.name()?;
    let dst_off = match c.peek() {
        Some(b',') | None => std_off + 3600,
        Some(_) => -c.hms()?,
    };
    let (start, end) = if c.eat(b',') {
        let start = c.rule()?;
        c.eat(b',').then_some(())?;
        (start, c.rule()?)
    } else {
        // POSIX leaves the default to the implementation; use the US rules.
        (
            (TzDate::Month { m: 3, w: 2, d: 0 }, 7200),
            (TzDate::Month { m: 11, w: 1, d: 0 }, 7200),
        )
    };
    if c.peek().is_some() {
        return None;
    }
    let year = year_of_days((now + std_off).div_euclid(86_400));
    let in_dst = |y: i64| -> bool {
        // The start is given in standard time, the end in daylight time.
        let begins = start.0.day_in(y) * 86_400 + start.1 - std_off;
        let ends = end.0.day_in(y) * 86_400 + end.1 - dst_off;
        if begins < ends {
            (begins..ends).contains(&now)
        } else {
            !(ends..begins).contains(&now)
        }
    };
    Some(if in_dst(year) { dst_off } else { std_off })
}

/// `/home/me/x` → `~/x`.
pub(crate) fn tilde(path: &Path) -> String {
    let s = path.display().to_string();
    match dirs::home_dir() {
        Some(home) => {
            let h = home.display().to_string();
            if s == h {
                "~".to_owned()
            } else if let Some(rest) = s.strip_prefix(&format!("{h}/")) {
                format!("~/{rest}")
            } else {
                s
            }
        }
        None => s,
    }
}

/// The file name of a shell path (`/usr/bin/zsh` → `zsh`).
fn shell_name(shell: &str) -> String {
    Path::new(shell)
        .file_name()
        .map_or_else(|| shell.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// The UI drawer contents of a services terminal snapshot.
pub(crate) fn drawer_snapshot(s: &TerminalSnapshot) -> TerminalDrawerSnapshot {
    let start = s.lines.len().saturating_sub(MAX_TERMINAL_LINES);
    TerminalDrawerSnapshot {
        shell: shell_name(&s.shell),
        cwd: tilde(Path::new(&s.cwd)),
        running: s.running,
        exit_code: s.exit_code.map(i64::from),
        lines: s.lines[start..]
            .iter()
            .map(|l| TerminalDrawerLine {
                text: l.text.clone(),
                spans: l
                    .spans
                    .iter()
                    .map(|sp| TerminalSpan {
                        start: sp.start,
                        end: sp.end,
                        fg: sp.fg.clone(),
                        bold: sp.bold,
                    })
                    .collect(),
            })
            .collect(),
        detected_errors: s
            .detected_errors
            .iter()
            .rev()
            .take(MAX_TERMINAL_ERRORS)
            .rev()
            .map(|e| TerminalDrawerError {
                path: e.path.clone(),
                line: e.line,
                col: e.col,
                text: e.text.clone(),
            })
            .collect(),
    }
}

/// The public `TerminalSnapshot` payload (zero-based error lines and columns).
pub(crate) fn terminal_payload(s: &TerminalSnapshot) -> ProtoTerminal {
    let start = s.lines.len().saturating_sub(MAX_TERMINAL_LINES);
    ProtoTerminal {
        cwd: s.cwd.clone(),
        shell: shell_name(&s.shell),
        running: s.running,
        exit_code: if s.running {
            None
        } else {
            s.exit_code.map(i64::from)
        },
        lines: s.lines[start..]
            .iter()
            .map(|l| ProtoLine {
                text: l.text.clone(),
            })
            .collect(),
        detected_errors: s
            .detected_errors
            .iter()
            .rev()
            .take(MAX_TERMINAL_ERRORS)
            .rev()
            .map(|e| TerminalError {
                path: e.path.clone(),
                line: e.line.saturating_sub(1),
                col: e.col.saturating_sub(1),
                text: e.text.clone(),
            })
            .collect(),
    }
}

/// The public `AgentActivity` payload, capped to the ABI limits (newest edits and logs).
pub(crate) fn agent_payload(a: &AgentActivitySnapshot) -> AgentActivity {
    AgentActivity {
        follow_enabled: a.follow_enabled,
        active_task_id: a.active_task_id.clone(),
        tasks: a
            .tasks
            .iter()
            .take(MAX_TASKS)
            .map(|t| {
                let edits = t.recent_edits.len().saturating_sub(MAX_EDITS_PER_TASK);
                let logs = t.log.len().saturating_sub(MAX_LOGS_PER_TASK);
                zeile_protocol::AgentTask {
                    id: t.id.clone(),
                    project: t.project.clone(),
                    project_path: t.project_path.clone(),
                    title: t.title.clone(),
                    agent: t.agent.clone(),
                    status: t.status.clone(),
                    active_file: t.active_file.clone(),
                    active_line: t.active_line,
                    recent_edits: t.recent_edits[edits..]
                        .iter()
                        .map(|e| zeile_protocol::AgentEdit {
                            path: e.path.clone(),
                            line: e.line,
                            added: e.added,
                            removed: e.removed,
                            summary: e.summary.clone(),
                        })
                        .collect(),
                    log: t.log[logs..].to_vec(),
                }
            })
            .collect(),
    }
}

/// A Wrapped report as the public `StatsInfo` payload. Every minute figure is measured
/// active time; activity scores only rank and never stand in for minutes.
pub(crate) fn stats_info(r: &WrappedReport) -> StatsInfo {
    let total_score: u64 = r.daily_activity.iter().map(|d| d.score).sum();
    let any = r.total_active_mins > 0
        || r.total_lines_added > 0
        || r.total_lines_removed > 0
        || r.total_saves > 0
        || !r.top_languages.is_empty()
        || total_score > 0;
    let amounts = |buckets: &[zeile_services::StatBucket]| -> Vec<StatAmount> {
        buckets
            .iter()
            .map(|b| StatAmount {
                name: b.name.clone(),
                minutes: b.active_mins,
            })
            .collect()
    };
    StatsInfo {
        period: r.period.clone(),
        minutes: r.total_active_mins,
        lines: r.total_lines_added,
        saves: r.total_saves,
        streak_days: r.streak_days,
        daily_minutes: r.daily_activity.iter().map(|d| d.active_mins).collect(),
        languages: amounts(&r.top_languages),
        projects: amounts(&r.top_projects),
        peak_hour: if any { i64::from(r.peak_hour) } else { -1 },
        favorite_theme: r.favorite_theme.clone(),
        favorite_keymap: r.favorite_keymap.clone(),
        plugin_runs: r.total_plugin_runs,
    }
}

/// `period -> JSON StatsInfo` for every period of the store.
pub(crate) fn stats_payloads(store: &StatsStore) -> BTreeMap<String, String> {
    STATS_PERIODS
        .iter()
        .map(|p| {
            let json = StatsPeriod::parse(p)
                .and_then(|period| store.wrapped(period).ok())
                .and_then(|r| serde_json::to_string(&stats_info(&r)).ok())
                .unwrap_or_else(|| empty_stats_json(p));
            ((*p).to_owned(), json)
        })
        .collect()
}

/// A registry entry of the public ABI, with the live enabled state.
fn registry_entry(e: &InstalledExtension, enabled: bool) -> PluginRegistryEntry {
    PluginRegistryEntry {
        name: e.name.clone(),
        kind: e.kind.clone(),
        version: e.version.clone(),
        description: e.description.clone(),
        author: e.author.clone(),
        source: e.source.clone(),
        path: e.path.clone(),
        builtin: e.builtin,
        enabled,
    }
}

/// Stats payloads computed at one stats revision and time.
type StatsCache = (u64, Instant, BTreeMap<String, String>);

/// A background command an agent task runs.
struct AgentRun {
    session: TerminalSession,
    /// Absolute output lines (see [`TerminalSnapshot::total_lines_emitted`]) already
    /// copied into the task log. Monotonic, so logs keep streaming once the scrollback
    /// is full.
    seen_emitted: u64,
    /// `stop` killed the process; the task ends when the exit is observed.
    stopping: bool,
}

/// An install or update running off the UI thread.
struct ExtensionJob {
    /// What the status line says while it runs, e.g. `Installing owner/repo…`.
    label: String,
    /// The installed name an update replaces (its plugin is unloaded before reloading).
    update_of: Option<String>,
    rx: Receiver<Result<InstalledExtension, String>>,
}

/// Shown when Agent Studio is asked to start a task without a configured agent.
pub(crate) const AGENT_COMMAND_HINT: &str =
    "Configure agent_command in config.mr (e.g. [\"claude\", \"-p\"]) to launch agent tasks";

/// The not yet logged output of an agent run: finished lines after absolute line
/// `seen` (plus the unfinished last line once the process exited), and the new
/// watermark. Lines that scrolled out of the snapshot before they were read are lost,
/// but streaming never stalls on a full scrollback.
pub(crate) fn fresh_agent_lines(snap: &TerminalSnapshot, seen: u64) -> (Vec<String>, u64) {
    let first = snap.first_line_index;
    let retained = u64::try_from(snap.lines.len()).unwrap_or(u64::MAX);
    let end = if snap.running {
        snap.total_lines_emitted
    } else {
        first.saturating_add(retained)
    };
    let start = seen.max(first);
    let fresh = (start..end)
        .filter_map(|abs| {
            let i = usize::try_from(abs - first).ok()?;
            snap.lines.get(i)
        })
        .map(|l| l.text.clone())
        .filter(|l| !l.trim().is_empty())
        .collect();
    (fresh, end.max(seen))
}

/// The workbench state the controller owns.
pub(crate) struct Studio {
    /// The drawer as the UI shows it.
    pub(crate) drawer: TerminalDrawer,
    /// The live PTY behind the drawer.
    pub(crate) terminal: Option<TerminalSession>,
    /// Fixed terminal contents for scenes and tests (no process).
    pub(crate) terminal_mock: Option<TerminalSnapshot>,
    /// The last terminal snapshot, for change detection and plugin payloads.
    pub(crate) terminal_last: Option<TerminalSnapshot>,
    last_terminal_poll: f64,
    /// Discovered projects (newest scan).
    pub(crate) projects: Vec<ProjectInfo>,
    pub(crate) projects_rx: Option<Receiver<Vec<ProjectInfo>>>,
    pub(crate) projects_scanned: bool,
    /// Project roots opened before, most recent first.
    pub(crate) recent_roots: Vec<PathBuf>,
    /// Agent tasks across projects and the follow switch.
    pub(crate) agent: AgentActivitySnapshot,
    /// The HUD and highlighted lines while following.
    pub(crate) banner: AgentFollowBanner,
    agent_runs: HashMap<String, AgentRun>,
    /// The full prompt of each task, for `retry` (titles are cut to 80 characters).
    agent_prompts: HashMap<String, String>,
    agent_seq: u64,
    /// Plugin installs and updates in flight.
    extension_jobs: Vec<ExtensionJob>,
    /// The local usage store: on disk interactively, in memory for tests and scenes.
    pub(crate) stats: Option<StatsStore>,
    /// Bumped on every recorded event.
    pub(crate) stats_rev: u64,
    stats_cache: RefCell<Option<StatsCache>>,
    line_counts: HashMap<BufferId, usize>,
    last_heartbeat: f64,
    pub(crate) last_input: Option<Instant>,
    /// Plugins disabled this session through the plugin manager.
    pub(crate) disabled: BTreeSet<String>,
    /// The detected Omarchy system theme, and the generation it was read at.
    pub(crate) omarchy: Option<OmarchyTheme>,
    pub(crate) omarchy_gen: Option<String>,
    last_omarchy_check: f64,
}

impl std::fmt::Debug for Studio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Studio")
            .field("drawer_visible", &self.drawer.visible)
            .field("projects", &self.projects.len())
            .field("tasks", &self.agent.tasks.len())
            .finish_non_exhaustive()
    }
}

impl Studio {
    /// A studio with its stats store open at `stats_path` (in memory when `None` or
    /// unopenable).
    pub(crate) fn new(stats_path: Option<&Path>) -> Self {
        let stats = match stats_path {
            Some(p) => StatsStore::open(p).or_else(|_| StatsStore::open_in_memory()),
            None => StatsStore::open_in_memory(),
        }
        .ok();
        if let Some(s) = &stats {
            s.set_utc_offset_secs(if stats_path.is_some() {
                local_utc_offset_secs()
            } else {
                0
            });
        }
        Self {
            drawer: TerminalDrawer::default(),
            terminal: None,
            terminal_mock: None,
            terminal_last: None,
            last_terminal_poll: f64::NEG_INFINITY,
            projects: Vec::new(),
            projects_rx: None,
            projects_scanned: false,
            recent_roots: Vec::new(),
            agent: AgentActivitySnapshot::default(),
            banner: AgentFollowBanner::default(),
            agent_runs: HashMap::new(),
            agent_prompts: HashMap::new(),
            agent_seq: 0,
            extension_jobs: Vec::new(),
            stats,
            stats_rev: 0,
            stats_cache: RefCell::new(None),
            line_counts: HashMap::new(),
            last_heartbeat: 0.0,
            last_input: None,
            disabled: BTreeSet::new(),
            omarchy: None,
            omarchy_gen: None,
            last_omarchy_check: f64::NEG_INFINITY,
        }
    }

    /// A clean studio for a scene: no processes, no tasks, a fresh in-memory store. The
    /// detected Omarchy theme stays.
    pub(crate) fn reset_for_scene(&mut self) {
        let omarchy = self.omarchy.take();
        let generation = self.omarchy_gen.take();
        if let Some(t) = &self.terminal {
            t.kill();
        }
        for run in self.agent_runs.values() {
            run.session.kill();
        }
        *self = Self::new(None);
        self.omarchy = omarchy;
        self.omarchy_gen = generation;
    }

    /// The terminal as plugins and the drawer see it: the live session, else the mock.
    pub(crate) fn terminal_snapshot(&self) -> Option<TerminalSnapshot> {
        self.terminal
            .as_ref()
            .map(TerminalSession::snapshot)
            .or_else(|| self.terminal_mock.clone())
    }

    /// Forgets cached Wrapped stats so the next snapshot recomputes them.
    pub(crate) fn invalidate_stats(&self) {
        self.stats_cache.replace(None);
    }

    /// `period -> StatsInfo JSON`, recomputed when events arrived (at most every few
    /// seconds while they keep arriving).
    pub(crate) fn stats_map(&self) -> BTreeMap<String, String> {
        let Some(store) = &self.stats else {
            return BTreeMap::new();
        };
        let fresh = self
            .stats_cache
            .borrow()
            .as_ref()
            .is_some_and(|(rev, at, _)| *rev == self.stats_rev || at.elapsed() < STATS_REFRESH);
        if !fresh {
            let map = stats_payloads(store);
            self.stats_cache
                .replace(Some((self.stats_rev, Instant::now(), map)));
        }
        self.stats_cache
            .borrow()
            .as_ref()
            .map(|(_, _, m)| m.clone())
            .unwrap_or_default()
    }

    /// Forgets the per-buffer line counts (buffer ids restart with a new workspace).
    pub(crate) fn reset_line_counts(&mut self) {
        self.line_counts.clear();
    }

    /// Sets a buffer's line count without recording an edit: text that came from disk
    /// was not typed by the user.
    pub(crate) fn set_line_baseline(&mut self, id: BufferId, lines: usize) {
        self.line_counts.insert(id, lines);
    }

    /// The full prompt task `id` was started with.
    #[cfg(test)]
    pub(crate) fn agent_prompt(&self, id: &str) -> Option<&str> {
        self.agent_prompts.get(id).map(String::as_str)
    }

    /// Whether an agent task still has a process being tracked.
    #[cfg(test)]
    pub(crate) fn agent_run_tracked(&self, id: &str) -> bool {
        self.agent_runs.contains_key(id)
    }

    /// Whether plugin installs or updates are still running.
    #[cfg(test)]
    pub(crate) fn extension_jobs_pending(&self) -> bool {
        !self.extension_jobs.is_empty()
    }

    fn next_task_id(&mut self) -> String {
        loop {
            self.agent_seq += 1;
            let id = format!("t{}", self.agent_seq);
            if self.agent.tasks.iter().all(|t| t.id != id) {
                return id;
            }
        }
    }
}

impl Controller {
    // ----- snapshot payloads ---------------------------------------------------------

    /// Fills one workbench part of a plugin snapshot.
    pub(crate) fn fill_studio_part(&self, part: Part, snap: &mut zeile_plugin_host::HostSnapshot) {
        match part {
            Part::Terminal => {
                if let Some(t) = &self.studio.terminal_last {
                    snap.terminal_snapshot_json =
                        serde_json::to_string(&terminal_payload(t)).unwrap_or_default();
                }
            }
            Part::Projects => {
                let projects: Vec<ProtoProject> = self
                    .studio
                    .projects
                    .iter()
                    .map(|p| ProtoProject {
                        name: p.name.clone(),
                        path: p.path.clone(),
                        branch: p.branch.clone(),
                        dirty: p.dirty,
                        active: Path::new(&p.path) == self.root,
                        source: p.source.clone(),
                    })
                    .collect();
                snap.projects_json =
                    serde_json::to_string(&projects).unwrap_or_else(|_| "[]".into());
            }
            Part::AgentTasks => {
                snap.agent_activity_json =
                    serde_json::to_string(&agent_payload(&self.studio.agent))
                        .unwrap_or_else(|_| zeile_plugin_host::EMPTY_AGENT_ACTIVITY_JSON.into());
            }
            Part::Stats => snap.stats = self.studio.stats_map(),
            Part::Registry => {
                snap.plugins_registry_json =
                    serde_json::to_string(&self.plugin_registry()).unwrap_or_else(|_| "[]".into());
            }
            _ => {}
        }
    }

    /// Installed plugins, themes, and keymaps with their live enabled state.
    pub(crate) fn plugin_registry(&self) -> Vec<PluginRegistryEntry> {
        let configured = &self.config.config().plugins;
        zeile_services::list_installed_extensions(
            self.opts.plugin_dir.as_deref(),
            self.opts.themes_dir.as_deref(),
            &builtin_extensions(),
        )
        .iter()
        .map(|e| {
            let enabled = match e.kind.as_str() {
                "plugin" => {
                    !self.studio.disabled.contains(&e.name)
                        && (configured.contains(&e.name) || self.plugins.plugin(&e.name).is_some())
                }
                "keymap" => true,
                _ => e.enabled,
            };
            registry_entry(e, enabled)
        })
        .collect()
    }

    /// Studio data changed: plugins that read it re-render.
    pub(crate) fn studio_changed(&mut self) {
        self.parts_changed(&Part::STUDIO);
        self.bump();
    }

    // ----- periodic work -------------------------------------------------------------

    /// Terminal output, agent runs, project scans, heartbeats, and the Omarchy theme.
    pub(crate) fn poll_studio(&mut self, now: f64) {
        // Terminal output streams, so it speaks only for itself.
        let terminal = self.poll_terminal(now);
        if terminal {
            self.part_changed(Part::Terminal);
            self.bump();
        }
        let mut changed = self.poll_agent_runs();
        changed |= self.poll_projects();
        changed |= self.poll_extension_jobs();
        if changed {
            self.studio_changed();
        }
        if terminal || changed {
            self.refresh_open_plugins();
        }
        if now - self.studio.last_heartbeat >= HEARTBEAT_INTERVAL {
            let elapsed = if self.studio.last_heartbeat <= 0.0 {
                0.0
            } else {
                now - self.studio.last_heartbeat
            };
            self.studio.last_heartbeat = now;
            self.heartbeat(elapsed);
        }
        if now - self.studio.last_omarchy_check >= OMARCHY_INTERVAL {
            self.studio.last_omarchy_check = now;
            self.check_omarchy();
        }
    }

    fn poll_terminal(&mut self, now: f64) -> bool {
        if now - self.studio.last_terminal_poll < TERMINAL_POLL {
            return false;
        }
        self.studio.last_terminal_poll = now;
        let snap = self.studio.terminal_snapshot();
        if snap == self.studio.terminal_last {
            return false;
        }
        if let Some(s) = &snap {
            self.studio.drawer.snapshot = drawer_snapshot(s);
        }
        self.studio.terminal_last = snap;
        true
    }

    // ----- terminal ------------------------------------------------------------------

    fn waker_fn(&self) -> zeile_services::Waker {
        let slot = std::sync::Arc::clone(&self.waker);
        std::sync::Arc::new(move || {
            if let Some(w) = slot.lock().ok().and_then(|g| g.clone()) {
                w();
            }
        })
    }

    /// A live (still running) terminal session exists.
    fn terminal_live(&self) -> bool {
        self.studio
            .terminal
            .as_ref()
            .is_some_and(TerminalSession::is_running)
    }

    /// The folder a terminal for `cwd` starts in, the project itself for `""`.
    pub(crate) fn terminal_dir(&self, cwd: &str) -> Result<PathBuf, String> {
        let dir = if cwd.trim().is_empty() {
            self.root.clone()
        } else {
            PathBuf::from(cwd)
        };
        if dir.is_dir() {
            Ok(dir)
        } else {
            Err(format!("{} is not a directory", dir.display()))
        }
    }

    /// Starts `command` (or an interactive shell when empty) in `cwd` (the project root
    /// when empty) and shows the drawer. A running shell gets the command typed instead.
    pub(crate) fn terminal_open(&mut self, cwd: &str, command: &str) -> Result<(), String> {
        self.studio.drawer.visible = true;
        let command = command.trim();
        let dir = self.terminal_dir(cwd)?;
        // A shell started elsewhere must not run this command: restart it in `dir`.
        let elsewhere = self.studio.terminal.as_ref().is_some_and(|t| {
            let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            canon(Path::new(&t.snapshot().cwd)) != canon(&dir)
        });
        if elsewhere {
            self.close_terminal_session();
        }
        if self.terminal_live() && !command.is_empty() {
            return self.terminal_type(&format!("{command}\r"));
        }
        if self.terminal_live() && command.is_empty() {
            self.studio.drawer.focused = true;
            return Ok(());
        }
        if self.offline {
            // Scenes never start processes: show what would run.
            let mock = self
                .studio
                .terminal_mock
                .get_or_insert_with(|| TerminalSnapshot {
                    cwd: dir.display().to_string(),
                    shell: zeile_services::default_shell(),
                    ..TerminalSnapshot::default()
                });
            if !command.is_empty() {
                mock.lines.push(zeile_services::TerminalLine {
                    text: format!("$ {command}"),
                    spans: Vec::new(),
                });
            }
            self.studio.last_terminal_poll = f64::NEG_INFINITY;
            return Ok(());
        }
        let session = TerminalSession::spawn(
            &dir,
            (!command.is_empty()).then_some(command),
            PTY_COLS,
            PTY_ROWS,
            Some(self.waker_fn()),
        )?;
        self.studio.terminal = Some(session);
        self.studio.terminal_mock = None;
        self.studio.last_terminal_poll = f64::NEG_INFINITY;
        if command.is_empty() {
            self.studio.drawer.focused = true;
        }
        self.record_plugin_activity("terminal");
        Ok(())
    }

    /// Kills the terminal process and forgets its output (the drawer stays as it is).
    pub(crate) fn close_terminal_session(&mut self) {
        if let Some(t) = self.studio.terminal.take() {
            t.kill();
        }
        self.studio.terminal_mock = None;
        self.studio.terminal_last = None;
        self.studio.drawer.snapshot = TerminalDrawerSnapshot::default();
        self.studio.last_terminal_poll = f64::NEG_INFINITY;
        self.part_changed(Part::Terminal);
    }

    /// Types `data` into the live terminal.
    fn terminal_type(&mut self, data: &str) -> Result<(), String> {
        match &self.studio.terminal {
            Some(t) if t.is_running() => t.send_input(data),
            _ => Err("no terminal is running".to_owned()),
        }
    }

    /// `editor.terminal_send`: opens a terminal when needed; `\x03` interrupts and a
    /// `clear` line also clears the scrollback.
    pub(crate) fn terminal_send(&mut self, input: &str) -> Result<(), String> {
        self.studio.drawer.visible = true;
        if input == "\u{3}" {
            return if self.terminal_live() {
                self.terminal_type(input)
            } else {
                Ok(())
            };
        }
        let line = input.trim_end_matches(['\n', '\r']);
        if line.trim() == "clear" {
            self.terminal_clear();
            if !self.terminal_live() {
                return Ok(());
            }
        }
        if !self.terminal_live() {
            // A finished command: run the line as the next one.
            return self.terminal_open("", line);
        }
        let data = if input.ends_with('\n') || input.ends_with('\r') {
            format!("{line}\r")
        } else {
            input.to_owned()
        };
        self.terminal_type(&data)
    }

    pub(crate) fn terminal_clear(&mut self) {
        if let Some(t) = &self.studio.terminal {
            t.clear();
        }
        if let Some(m) = &mut self.studio.terminal_mock {
            m.lines.clear();
            m.detected_errors.clear();
        }
        self.studio.last_terminal_poll = f64::NEG_INFINITY;
    }

    pub(crate) fn toggle_terminal(&mut self) {
        let d = &mut self.studio.drawer;
        d.visible = !d.visible;
        d.focused = d.visible;
        if d.visible
            && self.studio.terminal.is_none()
            && self.studio.terminal_mock.is_none()
            && let Err(e) = self.terminal_open("", "")
        {
            self.status(Severity::Error, format!("terminal: {e}"));
        }
        self.bump();
    }

    /// A terminal command from the drawer UI.
    pub(crate) fn terminal_command(&mut self, cmd: zeile_ui_rune::UiCommand) {
        use zeile_ui_rune::UiCommand as U;
        let result = match cmd {
            U::ToggleTerminal => {
                self.toggle_terminal();
                Ok(())
            }
            U::FocusTerminal => {
                self.studio.drawer.focused = self.studio.drawer.visible;
                Ok(())
            }
            U::BlurTerminal => {
                self.studio.drawer.focused = false;
                self.focus_text_pane();
                Ok(())
            }
            U::TerminalEdit(input) => {
                self.studio.drawer.input = input.chars().take(4096).collect();
                Ok(())
            }
            U::TerminalInput(line) => {
                self.studio.drawer.input.clear();
                if line.trim().is_empty() {
                    if self.terminal_live() {
                        self.terminal_type("\r")
                    } else {
                        Ok(())
                    }
                } else {
                    self.terminal_send(&format!("{line}\n"))
                }
            }
            U::TerminalInterrupt => {
                self.studio.drawer.input.clear();
                self.terminal_send("\u{3}")
            }
            U::TerminalClear => {
                self.terminal_clear();
                Ok(())
            }
            U::TerminalKill => {
                if let Some(t) = &self.studio.terminal {
                    t.kill();
                }
                Ok(())
            }
            U::OpenTerminalError { path, line, col } => {
                self.open_terminal_location(&path, line, col);
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(e) = result {
            self.status(Severity::Error, format!("terminal: {e}"));
        }
        self.studio.last_terminal_poll = f64::NEG_INFINITY;
        self.bump();
    }

    /// Opens a `path:line:col` (one-based) printed in the terminal, relative to its cwd.
    pub(crate) fn open_terminal_location(&mut self, path: &str, line: usize, col: usize) {
        let base = self
            .studio
            .terminal_last
            .as_ref()
            .map(|t| PathBuf::from(&t.cwd))
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| self.root.clone());
        let full = if Path::new(path).is_absolute() {
            PathBuf::from(path)
        } else {
            base.join(path)
        };
        let target = if full.is_file() {
            full
        } else {
            self.resolve(path)
        };
        match self.open_path(&target) {
            Ok(_) => {
                self.goto(line.saturating_sub(1), col.saturating_sub(1));
                self.studio.drawer.focused = false;
                self.note_focus();
            }
            Err(e) => self.status(Severity::Warning, format!("{path}: {e}")),
        }
    }

    // ----- projects ------------------------------------------------------------------

    /// Starts a project scan (`repot` and recent roots) off the UI thread; scenes and
    /// isolated runs scan only the workspace and recent roots, synchronously.
    pub(crate) fn refresh_projects(&mut self) {
        if self.offline {
            return;
        }
        let root = self.root.clone();
        let recent = self.studio.recent_roots.clone();
        let use_repot = !self.agents.prefs.hide_repot;
        if !self.opts.system {
            self.studio.projects = zeile_services::discover_projects_with(&root, &recent, &[]);
            self.studio.projects_scanned = true;
            self.studio_changed();
            return;
        }
        if self.studio.projects_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let waker = self.waker_fn();
        let spawned = std::thread::Builder::new()
            .name("zeile-projects".to_owned())
            .spawn(move || {
                let projects = if use_repot {
                    zeile_services::discover_projects(&root, &recent)
                } else {
                    zeile_services::discover_projects_with(&root, &recent, &[])
                };
                let _ = tx.send(projects);
                waker();
            });
        if spawned.is_ok() {
            self.studio.projects_rx = Some(rx);
        }
    }

    fn poll_projects(&mut self) -> bool {
        let Some(rx) = &self.studio.projects_rx else {
            return false;
        };
        match rx.try_recv() {
            Ok(projects) => {
                self.studio.projects = projects;
                self.studio.projects_scanned = true;
                self.studio.projects_rx = None;
                self.refresh_agent_view();
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.studio.projects_rx = None;
                false
            }
        }
    }

    /// Opens the project switcher (the `projects` plugin), scanning on open.
    pub(crate) fn open_projects(&mut self) {
        if self.open_replacement(crate::replacements::Surface::ProjectPicker) {
            return;
        }
        self.refresh_projects();
        self.show_sidebar("projects");
    }

    /// The folder to go to for [`Self::switch_project`], `None` when it is open already.
    /// `edited` says that there will be unsaved changes by then.
    pub(crate) fn project_ahead(
        &self,
        path: &str,
        edited: bool,
    ) -> Result<Option<PathBuf>, String> {
        let target = std::fs::canonicalize(path).map_err(|e| format!("{path}: {e}"))?;
        if !target.is_dir() {
            return Err(format!("{path} is not a directory"));
        }
        if target == self.root && self.opts.project {
            return Ok(None);
        }
        if edited || self.dirty_buffer_count() > 0 {
            return Err("save or discard your changes before switching projects".to_owned());
        }
        Ok(Some(target))
    }

    /// `editor.switch_project`: saves this workspace's session, then re-roots services,
    /// git, the vault, plugins' policy, and the session on `path`.
    pub(crate) fn switch_project(&mut self, path: &str) -> Result<(), String> {
        let Some(target) = self.project_ahead(path, false)? else {
            return Ok(());
        };
        self.save_session();
        // Commands typed after the switch must never run in the previous project.
        self.close_terminal_session();
        self.studio.drawer.focused = false;
        let previous = std::mem::replace(&mut self.root, target.clone());
        let was_project = std::mem::replace(&mut self.opts.project, true);
        self.studio
            .recent_roots
            .retain(|p| p != &previous && p != &target);
        if was_project {
            self.studio.recent_roots.insert(0, previous);
        }
        self.studio.recent_roots.truncate(20);
        self.opts.root.clone_from(&target);
        if self.opts.session_path.is_some() {
            self.opts.session_path = crate::session::default_session_path(&target);
        }
        self.rebuild_services();
        self.end_agent_turns();
        self.live_root_changed();
        self.plugins
            .set_policy(PluginBrokerPolicy::for_workspace(&target));
        self.reset_workspace_state();
        let reopened = if self.offline {
            0
        } else {
            self.restore_session()
        };
        if reopened == 0 {
            crate::scenes::welcome(self);
        }
        for p in &mut self.studio.projects {
            p.active = Path::new(&p.path) == target;
        }
        self.refresh_projects();
        self.refresh_git_status();
        self.request_knowledge();
        self.studio_changed();
        self.refresh_open_plugins();
        let name = target.file_name().map_or_else(
            || target.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        self.status(Severity::Info, format!("Switched to {name}"));
        Ok(())
    }

    // ----- agents --------------------------------------------------------------------

    /// Rebuilds the HUD from the active task and the follow switch.
    pub(crate) fn update_agent_banner(&mut self) {
        let a = &self.studio.agent;
        let task = a.active_task();
        let following = a.follow_enabled;
        let (added, removed) = task.map_or((0, 0), |t| {
            t.recent_edits
                .iter()
                .fold((0, 0), |(x, y), e| (x + e.added, y + e.removed))
        });
        let banner = &mut self.studio.banner;
        banner.active = following;
        banner.task_title = task.map(|t| t.title.clone()).unwrap_or_default();
        banner.agent_name = task.map(|t| t.agent.clone()).unwrap_or_default();
        banner.project = task.map(|t| t.project.clone()).unwrap_or_default();
        banner.summary = if task.is_some() {
            format!("+{added} -{removed} · Following live")
        } else {
            "Following live".to_owned()
        };
        if !following {
            banner.highlighted_lines.clear();
        }
        self.bump();
    }

    /// The task external edits are recorded into: the active one, else a new
    /// "External edits" task for this project.
    fn follow_task_id(&mut self) -> String {
        if self.studio.agent.active_task().is_some() {
            return self.studio.agent.active_task_id.clone();
        }
        let id = self.studio.next_task_id();
        let project = self
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.studio.agent.tasks.insert(
            0,
            AgentTask {
                id: id.clone(),
                project,
                project_path: self.root.display().to_string(),
                title: "External edits".to_owned(),
                agent: "agent".to_owned(),
                status: "running".to_owned(),
                ..AgentTask::default()
            },
        );
        self.studio.agent.active_task_id.clone_from(&id);
        id
    }

    /// A file changed on disk while following: record the edit, jump to it, and
    /// highlight the changed lines. `old` is the buffer text before the reload.
    pub(crate) fn follow_external_edit(&mut self, path: &Path, old: Option<&str>) {
        if !self.studio.agent.follow_enabled {
            return;
        }
        let rel = self.rel_path(path);
        let buffer = match self.buffer_for_path(path) {
            Some(id) => Some(id),
            None => self.open_path(path).ok(),
        };
        let new = buffer
            .and_then(|id| self.text_doc(id))
            .map(|d| d.text().to_string());
        let edit = match (old, new.as_deref()) {
            (Some(old), Some(new)) => AgentEdit::from_texts(&rel, old, new, now_ms()),
            _ => Some(AgentEdit {
                path: rel.clone(),
                summary: "updated on disk".to_owned(),
                ts_ms: now_ms(),
                ..AgentEdit::default()
            }),
        };
        let Some(edit) = edit else {
            return;
        };
        let (line, span) = (edit.line, edit.added.clamp(1, MAX_HIGHLIGHT));
        let id = self.follow_task_id();
        if let Some(t) = self.studio.agent.task_mut(&id) {
            t.push_log(format!("{rel}: {}", edit.summary));
        }
        self.studio.agent.record_edit(&id, edit);
        if let Some(b) = buffer {
            if let Some(p) = self.pane_showing(b) {
                self.ws.focus_pane(p);
            } else {
                self.focus_text_pane();
                self.ws.show_buffer(b);
            }
            self.goto(line, 0);
            self.studio.banner.buffer = Some(b);
            self.studio.banner.highlighted_lines = (line..line + span).collect();
        }
        self.update_agent_banner();
        self.studio_changed();
        self.refresh_open_plugins();
    }

    /// The command that starts an agent, when there is something to ask it.
    fn agent_program(&self, prompt: &str) -> Result<(String, Vec<String>), String> {
        if prompt.trim().is_empty() {
            return Err("describe the task first".to_owned());
        }
        let argv = &self.config.config().agent_command;
        match argv.split_first() {
            Some((program, args)) if !program.trim().is_empty() => {
                Ok((program.trim().to_owned(), args.to_vec()))
            }
            _ => Err(AGENT_COMMAND_HINT.to_owned()),
        }
    }

    /// Starts a background task: the configured `agent_command` with `prompt` as its
    /// last argument, run directly (never through a shell) in the project directory.
    fn agent_new_task(&mut self, prompt: &str) -> Result<String, String> {
        let prompt = prompt.trim();
        let (program, configured) = self.agent_program(prompt)?;
        let mut args = configured.clone();
        args.push(prompt.to_owned());
        let id = self.studio.next_task_id();
        let project = self
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut task = AgentTask {
            id: id.clone(),
            project,
            project_path: self.root.display().to_string(),
            title: prompt.chars().take(80).collect(),
            agent: shell_name(&program),
            status: "queued".to_owned(),
            ..AgentTask::default()
        };
        let shown = configured
            .iter()
            .fold(format!("$ {program}"), |acc, a| format!("{acc} {a}"));
        task.push_log(format!("{shown} {prompt:?}"));
        if !self.offline {
            let session = TerminalSession::spawn_argv(
                &self.root,
                &program,
                &args,
                PTY_COLS,
                PTY_ROWS,
                Some(self.waker_fn()),
            )?;
            task.status = "running".to_owned();
            self.studio.agent_runs.insert(
                id.clone(),
                AgentRun {
                    session,
                    seen_emitted: 0,
                    stopping: false,
                },
            );
        }
        self.studio.agent.tasks.insert(0, task);
        self.studio.agent.tasks.truncate(MAX_TASKS);
        self.studio
            .agent_prompts
            .insert(id.clone(), prompt.to_owned());
        let tasks = &self.studio.agent.tasks;
        self.studio
            .agent_prompts
            .retain(|k, _| tasks.iter().any(|t| &t.id == k));
        self.studio.agent.active_task_id.clone_from(&id);
        self.record_plugin_activity("agent");
        Ok(id)
    }

    /// Streams new output of agent runs into their logs and marks finished ones.
    fn poll_agent_runs(&mut self) -> bool {
        let mut changed = false;
        let mut finished = Vec::new();
        for (id, run) in &mut self.studio.agent_runs {
            let snap = run.session.snapshot();
            let (fresh, seen) = fresh_agent_lines(&snap, run.seen_emitted);
            run.seen_emitted = seen;
            let Some(t) = self.studio.agent.task_mut(id) else {
                // The task was dropped from the list: stop tracking its process.
                if !snap.running {
                    finished.push(id.clone());
                }
                continue;
            };
            for line in fresh {
                t.push_log(line);
                changed = true;
            }
            if !snap.running {
                if run.stopping {
                    t.status = "failed".to_owned();
                    t.push_log("stopped by you");
                } else {
                    t.status = if snap.exit_code == Some(0) {
                        "done"
                    } else {
                        "failed"
                    }
                    .to_owned();
                    t.push_log(format!("exit {}", snap.exit_code.unwrap_or(-1)));
                }
                finished.push(id.clone());
                changed = true;
            }
        }
        for id in finished {
            self.studio.agent_runs.remove(&id);
        }
        if changed {
            self.update_agent_banner();
        }
        changed
    }

    /// Whether [`Self::agent_control`] can do this now.
    pub(crate) fn agent_can(
        &self,
        action: &str,
        task_id: &str,
        payload: &str,
    ) -> Result<(), String> {
        if let Some(thread) = self.agents.thread(task_id) {
            match action {
                "approve" | "reject" => {
                    return crate::agents::thread_approval(thread, payload).map(|_| ());
                }
                "stop" | "focus" => return Ok(()),
                _ => {}
            }
        }
        let task = self.studio.agent.tasks.iter().find(|t| t.id == task_id);
        match action {
            "follow" => Ok(()),
            "new_task" => self.agent_program(payload).map(|_| ()),
            "focus" | "stop" | "approve" | "reject" | "retry" if task.is_none() => {
                Err(format!("no agent task `{task_id}`"))
            }
            "retry" => self.agent_program("again").map(|_| ()),
            "focus" | "stop" | "approve" | "reject" => Ok(()),
            other => Err(format!("unknown agent action `{other}`")),
        }
    }

    /// `editor.agent_control`.
    pub(crate) fn agent_control(
        &mut self,
        action: &str,
        task_id: &str,
        payload: &str,
    ) -> Result<(), String> {
        self.agent_can(action, task_id, payload)?;
        // Thread ids belong to the Agent Studio's provider threads.
        if let Some(result) = self.agent_thread_control(action, task_id, payload) {
            return result;
        }
        match action {
            "follow" => {
                self.studio.agent.follow_enabled = payload == "on";
                self.agents.follow_thread_only =
                    self.studio.agent.follow_enabled && self.agents.open;
                if self.studio.agent.follow_enabled && !self.agents.follow_thread_only {
                    self.jump_to_agent();
                }
                if self.agents.follow_thread_only {
                    // Wait for the selected thread's first edit, not an earlier external task.
                    self.studio.banner.active = false;
                } else {
                    self.update_agent_banner();
                }
            }
            "focus" => {
                if self.studio.agent.task_mut(task_id).is_none() {
                    return Err(format!("no agent task `{task_id}`"));
                }
                self.studio.agent.active_task_id = task_id.to_owned();
                self.jump_to_agent_task(task_id);
                self.update_agent_banner();
            }
            "new_task" => {
                let id = self.agent_new_task(payload)?;
                self.status(Severity::Info, format!("Started agent task {id}"));
                self.update_agent_banner();
            }
            "stop" => {
                let Some(t) = self.studio.agent.task_mut(task_id) else {
                    return Err(format!("no agent task `{task_id}`"));
                };
                match self.studio.agent_runs.get_mut(task_id) {
                    // Keep tracking the run: the task ends when the exit is observed.
                    Some(run) => {
                        if !run.stopping {
                            run.stopping = true;
                            t.push_log("stopping…");
                            run.session.kill();
                        }
                    }
                    None => {
                        t.status = "failed".to_owned();
                        t.push_log("stopped by you");
                    }
                }
                self.poll_agent_runs();
                self.update_agent_banner();
            }
            "approve" | "reject" => {
                let Some(t) = self.studio.agent.task_mut(task_id) else {
                    return Err(format!("no agent task `{task_id}`"));
                };
                t.status = if action == "approve" {
                    "done"
                } else {
                    "failed"
                }
                .to_owned();
                t.push_log(if action == "approve" {
                    "approved"
                } else {
                    "rejected"
                });
            }
            "retry" => {
                let title = self
                    .studio
                    .agent
                    .task_mut(task_id)
                    .map(|t| t.title.clone())
                    .ok_or_else(|| format!("no agent task `{task_id}`"))?;
                // Titles are cut to 80 characters; run what was asked.
                let prompt = self
                    .studio
                    .agent_prompts
                    .get(task_id)
                    .cloned()
                    .unwrap_or(title);
                self.agent_new_task(&prompt)?;
            }
            other => return Err(format!("unknown agent action `{other}`")),
        }
        self.studio_changed();
        Ok(())
    }

    /// Jumps to the active task's file and line (when following).
    fn jump_to_agent(&mut self) {
        let id = self.studio.agent.active_task_id.clone();
        if !id.is_empty() {
            self.jump_to_agent_task(&id);
        }
    }

    fn jump_to_agent_task(&mut self, id: &str) {
        let Some((file, line, project)) = self
            .studio
            .agent
            .tasks
            .iter()
            .find(|t| t.id == id)
            .map(|t| (t.active_file.clone(), t.active_line, t.project_path.clone()))
        else {
            return;
        };
        if file.is_empty() {
            return;
        }
        let base = if project.is_empty() {
            self.root.clone()
        } else {
            PathBuf::from(project)
        };
        let path = if Path::new(&file).is_absolute() {
            PathBuf::from(&file)
        } else {
            base.join(&file)
        };
        let target = if path.is_file() {
            path
        } else {
            self.resolve(&file)
        };
        if let Ok(b) = self.open_path(&target) {
            self.goto(line, 0);
            self.studio.banner.buffer = Some(b);
            self.studio.banner.highlighted_lines = vec![line];
        }
    }

    pub(crate) fn toggle_agent_follow(&mut self) {
        let on = !self.studio.agent.follow_enabled;
        let _ = self.agent_control("follow", "", if on { "on" } else { "off" });
        self.status(
            Severity::Info,
            if on {
                "Follow Agent: ON"
            } else {
                "Follow Agent: OFF"
            },
        );
    }

    // ----- plugin manager ------------------------------------------------------------

    fn extension_dirs(&self) -> Result<(PathBuf, PathBuf), String> {
        let plugins = self
            .opts
            .plugin_dir
            .clone()
            .ok_or("plugin management needs a plugins directory")?;
        let themes = self
            .opts
            .themes_dir
            .clone()
            .unwrap_or_else(|| plugins.with_file_name("themes"));
        Ok((plugins, themes))
    }

    /// Whether [`Self::plugin_manage`] can start this now.
    pub(crate) fn can_manage_plugin(&self, action: &str, spec: &str) -> Result<(), String> {
        let builtin = zeile_protocol::builtin_plugin_source(spec).is_some();
        match action {
            "install" => {
                self.extension_dirs()?;
                let spec = spec.trim();
                if spec.strip_prefix("github:").unwrap_or(spec).is_empty() {
                    return Err("name a repository to install".to_owned());
                }
            }
            "remove" => {
                if builtin || self.plugins.is_reserved_builtin(spec) {
                    return Err(format!("`{spec}` is built in; disable it instead"));
                }
                self.extension_dirs()?;
            }
            "update" => {
                if builtin {
                    return Err(format!("`{spec}` is built in and updates with Zeile"));
                }
                self.extension_dirs()?;
                self.update_source(spec)?;
            }
            "enable" => {
                if !builtin && self.plugins.plugin(spec).is_none() {
                    self.installed_plugin(spec)?;
                }
            }
            "disable" => {}
            other => return Err(format!("unknown plugin action `{other}`")),
        }
        Ok(())
    }

    fn update_source(&self, name: &str) -> Result<String, String> {
        self.plugin_registry()
            .into_iter()
            .find(|e| e.name == name && !e.builtin)
            .map(|e| e.source)
            .filter(|s| !s.is_empty() && s != "local")
            .ok_or_else(|| format!("`{name}` has no remembered source to update from"))
    }

    fn installed_plugin(&self, name: &str) -> Result<PathBuf, String> {
        let dir = self
            .opts
            .plugin_dir
            .as_ref()
            .ok_or("no plugins directory")?;
        zeile_services::installed_plugin_entry(dir, name)
            .ok_or_else(|| format!("plugin `{name}` is not installed"))
    }

    /// `editor.plugin_manage`.
    pub(crate) fn plugin_manage(&mut self, action: &str, spec: &str) -> Result<String, String> {
        self.can_manage_plugin(action, spec)?;
        let message = match action {
            "install" => {
                let (plugins, themes) = self.extension_dirs()?;
                // The plugin manager marks `owner/repo` as `github:owner/repo`.
                let spec = spec.trim();
                let spec = spec.strip_prefix("github:").unwrap_or(spec).to_owned();
                let label = format!("Installing {spec}…");
                self.spawn_extension_job(label.clone(), None, move || {
                    zeile_services::install_extension_from_git(&spec, &plugins, &themes)
                })?;
                label
            }
            "remove" => {
                let (plugins, themes) = self.extension_dirs()?;
                let msg = zeile_services::remove_extension(spec, &plugins, &themes)?;
                self.plugins.unload(spec);
                self.view_gates.remove(spec);
                self.close_plugin_views(spec);
                self.reload_theme_catalog();
                msg
            }
            "update" => {
                let (plugins, themes) = self.extension_dirs()?;
                let source = self.update_source(spec)?;
                let name = spec.to_owned();
                let label = format!("Updating {name}…");
                self.spawn_extension_job(label.clone(), Some(name.clone()), move || {
                    // Staged and swapped atomically: a failed fetch keeps the install.
                    zeile_services::update_extension_from_git(&name, &source, &plugins, &themes)
                })?;
                label
            }
            "enable" => {
                self.studio.disabled.remove(spec);
                if self.plugins.plugin(spec).is_none() {
                    self.load_plugin_named(spec)?;
                }
                format!("enabled `{spec}`")
            }
            "disable" => {
                self.studio.disabled.insert(spec.to_owned());
                self.close_plugin_views(spec);
                self.plugins.unload(spec);
                format!("disabled `{spec}`")
            }
            other => return Err(format!("unknown plugin action `{other}`")),
        };
        self.studio_changed();
        self.refresh_open_plugins();
        Ok(message)
    }

    /// Runs an install or update off the UI thread; [`Self::poll_extension_jobs`] picks
    /// up the result when the waker fires.
    fn spawn_extension_job(
        &mut self,
        label: String,
        update_of: Option<String>,
        work: impl FnOnce() -> Result<InstalledExtension, String> + Send + 'static,
    ) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        let waker = self.waker_fn();
        std::thread::Builder::new()
            .name("zeile-plugin-manager".to_owned())
            .spawn(move || {
                let _ = tx.send(work());
                waker();
            })
            .map_err(|e| format!("start the plugin manager worker: {e}"))?;
        self.studio.extension_jobs.push(ExtensionJob {
            label,
            update_of,
            rx,
        });
        Ok(())
    }

    /// Loads finished installs and updates and reports them on the status line.
    fn poll_extension_jobs(&mut self) -> bool {
        if self.studio.extension_jobs.is_empty() {
            return false;
        }
        let mut done = Vec::new();
        self.studio
            .extension_jobs
            .retain(|job| match job.rx.try_recv() {
                Ok(result) => {
                    done.push((job.label.clone(), job.update_of.clone(), result));
                    false
                }
                Err(TryRecvError::Empty) => true,
                Err(TryRecvError::Disconnected) => {
                    done.push((
                        job.label.clone(),
                        job.update_of.clone(),
                        Err("the worker stopped".to_owned()),
                    ));
                    false
                }
            });
        if done.is_empty() {
            return false;
        }
        for (label, update_of, result) in done {
            let outcome = result.and_then(|ext| {
                if let Some(name) = &update_of {
                    self.plugins.unload(name);
                }
                let msg = self.after_install(&ext)?;
                Ok(match update_of {
                    Some(name) => format!("updated `{name}`"),
                    None => msg,
                })
            });
            match outcome {
                Ok(msg) => self.status(Severity::Info, msg),
                Err(e) => {
                    let what = label.trim_end_matches('…');
                    self.status(Severity::Error, format!("plugins: {what}: {e}"));
                }
            }
        }
        true
    }

    /// Loads a freshly installed plugin (so its capability prompt appears) or theme.
    fn after_install(&mut self, ext: &InstalledExtension) -> Result<String, String> {
        if ext.kind == "theme" {
            self.reload_theme_catalog();
            return Ok(format!("installed theme `{}`", ext.name));
        }
        self.studio.disabled.remove(&ext.name);
        self.load_plugin_named(&ext.name)?;
        Ok(format!("installed plugin `{}`", ext.name))
    }

    /// Loads built-in or installed plugin `name`, raising its capability prompt.
    pub(crate) fn load_plugin_named(&mut self, name: &str) -> Result<(), String> {
        if zeile_protocol::builtin_plugin_source(name).is_some() {
            self.plugins.load_builtin(name)?;
        } else {
            let entry = self.installed_plugin(name)?;
            self.plugins.load_from_file(name, &entry)?;
        }
        self.next_prompt();
        Ok(())
    }

    /// Closes the sidebar panel and buffer of a plugin going away.
    pub(crate) fn close_plugin_views(&mut self, name: &str) {
        if self.sidebar_plugin.as_deref() == Some(name) {
            self.sidebar.clear();
            self.sidebar_plugin = None;
        }
        if let Some(id) = self.plugin_buffers.remove(name) {
            if self.ws.layout().panes().len() > 1
                && let Some(p) = self.pane_showing(id)
            {
                self.ws.focus_pane(p);
                self.ws.execute_command(zeile_core::CommandId::ClosePane);
            }
            self.ws.close_buffer(id);
        }
    }

    /// Rebuilds the theme catalog keeping the active theme.
    fn reload_theme_catalog(&mut self) {
        let mut cfg = self.config.config().clone();
        cfg.theme.clone_from(&self.theme_id);
        self.apply_theme_config(&cfg);
    }

    // ----- stats ---------------------------------------------------------------------

    fn project_name(&self) -> String {
        self.root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn active_language(&self) -> String {
        self.source
            .and_then(|id| self.text_doc(id))
            .map(|d| d.language().display_name().to_owned())
            .unwrap_or_default()
    }

    fn stats_recorded(&mut self) {
        self.studio.stats_rev = self.studio.stats_rev.wrapping_add(1);
        self.part_changed(Part::Stats);
    }

    /// A text buffer reached a new revision (`lines` now) or was saved.
    pub(crate) fn record_buffer_activity(
        &mut self,
        id: BufferId,
        language: zeile_core::LanguageId,
        lines: usize,
        saved: bool,
    ) {
        let before = self.studio.line_counts.insert(id, lines);
        if self.offline {
            return;
        }
        let Some(store) = &self.studio.stats else {
            return;
        };
        let project = self.project_name();
        let lang = language.display_name();
        let mut recorded = false;
        if let Some(before) = before
            && before != lines
        {
            let (added, removed) = if lines > before {
                ((lines - before) as u64, 0)
            } else {
                (0, (before - lines) as u64)
            };
            store.record_edit(&project, lang, added, removed);
            recorded = true;
        }
        if saved {
            store.record_save(&project, lang);
            recorded = true;
        }
        if recorded {
            self.stats_recorded();
        }
    }

    /// Records the active time since the last heartbeat when the user was recently active.
    fn heartbeat(&mut self, elapsed: f64) {
        let active = self
            .studio
            .last_input
            .is_some_and(|t| t.elapsed() <= IDLE_AFTER);
        if !active || elapsed <= 0.0 || self.offline {
            return;
        }
        let secs = elapsed.min(IDLE_AFTER.as_secs_f64()) as u64;
        let (project, lang) = (self.project_name(), self.active_language());
        let (theme, keymap) = (
            self.theme_id.clone(),
            self.ws.keymap().preset().id().to_owned(),
        );
        if let Some(store) = &self.studio.stats {
            store.record_heartbeat(&project, &lang, secs, &theme, &keymap);
        }
        self.stats_recorded();
        self.refresh_open_plugins();
    }

    /// One plugin export run (or a workbench action) for the plugin-runs count.
    pub(crate) fn record_plugin_activity(&mut self, plugin: &str) {
        if self.offline {
            return;
        }
        let fuel = self
            .plugins
            .plugin(plugin)
            .map_or(0, |p| p.telemetry.fuel_used);
        if let Some(store) = &self.studio.stats {
            store.record_plugin_run(plugin, fuel);
        }
        self.stats_recorded();
    }

    pub(crate) fn note_input(&mut self) {
        self.live_notes.cancel_jump();
        self.studio.last_input = Some(Instant::now());
    }

    // ----- Omarchy -------------------------------------------------------------------

    /// Re-reads the Omarchy theme when its generation changed on disk, and repaints live
    /// when it is the active theme.
    pub(crate) fn check_omarchy(&mut self) {
        if !self.opts.system {
            return;
        }
        let generation = zeile_services::omarchy_theme_generation();
        if generation.is_some() && generation == self.studio.omarchy_gen {
            return;
        }
        let theme = zeile_services::load_omarchy_theme();
        if theme.is_none() && self.studio.omarchy.is_none() {
            self.studio.omarchy_gen = generation;
            return;
        }
        let first = self.studio.omarchy_gen.is_none() && self.studio.omarchy.is_none();
        self.studio.omarchy_gen = generation;
        if theme == self.studio.omarchy {
            return;
        }
        self.set_omarchy_theme(theme);
        if !first && self.theme_id == crate::themes::OMARCHY_ID {
            let name = self.theme_name();
            self.status(Severity::Info, format!("Theme: {name} (live from Omarchy)"));
        }
    }

    /// Registers (or with `None` removes) the Omarchy palette and repaints when active.
    pub(crate) fn set_omarchy_theme(&mut self, theme: Option<OmarchyTheme>) {
        self.studio.omarchy = theme;
        let active = self.theme_id.clone();
        let cfg = self.config.config().clone();
        let wanted = self.chosen_theme.clone().unwrap_or(cfg.theme.clone());
        let mut cfg = cfg;
        // Keep whatever is active unless the config asks for the system theme.
        cfg.theme = if crate::themes::wants_omarchy(&wanted) {
            wanted
        } else {
            active
        };
        self.apply_theme_config(&cfg);
        self.bump();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeile_services::{DailyActivity, StatBucket, TerminalBuffer};

    fn snapshot_of(buf: &TerminalBuffer, running: bool) -> TerminalSnapshot {
        TerminalSnapshot {
            running,
            lines: buf.lines(),
            total_lines_emitted: buf.total_lines_emitted(),
            first_line_index: buf.first_line_index(),
            ..TerminalSnapshot::default()
        }
    }

    #[test]
    fn agent_logs_keep_streaming_past_a_full_scrollback() {
        let mut buf = TerminalBuffer::new(MAX_TERMINAL_LINES);
        let mut seen = 0;
        let mut logged = Vec::new();
        for batch in 0..4 {
            for i in 0..150 {
                buf.feed(format!("line {}\r\n", batch * 150 + i).as_bytes());
            }
            let (fresh, next) = fresh_agent_lines(&snapshot_of(&buf, true), seen);
            assert_eq!(fresh.len(), 150, "batch {batch} streams in full");
            seen = next;
            logged.extend(fresh);
        }
        assert_eq!(buf.total_lines_emitted(), 600);
        assert!(
            buf.first_line_index() > 0,
            "the scrollback dropped old lines"
        );
        assert_eq!(logged.len(), 600);
        assert_eq!(logged[551], "line 551");
        assert_eq!(logged.last().map(String::as_str), Some("line 599"));

        // Nothing new: nothing logged twice.
        let (fresh, _) = fresh_agent_lines(&snapshot_of(&buf, true), seen);
        assert!(fresh.is_empty());
        // The unfinished last line arrives once the process exited.
        buf.feed(b"done without newline");
        assert!(
            fresh_agent_lines(&snapshot_of(&buf, true), seen)
                .0
                .is_empty()
        );
        let (fresh, _) = fresh_agent_lines(&snapshot_of(&buf, false), seen);
        assert_eq!(fresh, ["done without newline"]);
    }

    /// A slim TZif v2 file: an empty v1 block, one transition, and a footer rule.
    fn slim_tzif(rule: &str, std_off: i32) -> Vec<u8> {
        let header = |timecnt: u32, typecnt: u32, charcnt: u32| {
            let mut h = b"TZif2".to_vec();
            h.extend([0; 15]);
            for count in [0, 0, 0, timecnt, typecnt, charcnt] {
                h.extend(u32::to_be_bytes(count));
            }
            h
        };
        let mut b = header(0, 0, 0);
        b.extend(header(1, 1, 4));
        b.extend(i64::to_be_bytes(-2_000_000_000));
        b.push(0);
        b.extend(i32::to_be_bytes(std_off));
        b.extend([0, 0]);
        b.extend(b"STD\0");
        b.push(b'\n');
        b.extend(rule.as_bytes());
        b.push(b'\n');
        b
    }

    #[test]
    fn slim_tzif_v2_files_use_the_footer_rule() {
        let berlin = slim_tzif("CET-1CEST,M3.5.0,M10.5.0/3", 3600);
        let summer = days_from_civil(2026, 7, 1) * 86_400;
        let winter = days_from_civil(2026, 1, 15) * 86_400;
        assert_eq!(tzif_offset(&berlin, summer), Some(7200));
        assert_eq!(tzif_offset(&berlin, winter), Some(3600));
        // 2026-03-29 01:00 UTC is when Berlin springs forward.
        let switch = days_from_civil(2026, 3, 29) * 86_400 + 3600;
        assert_eq!(tzif_offset(&berlin, switch - 1), Some(3600));
        assert_eq!(tzif_offset(&berlin, switch), Some(7200));

        let tokyo = slim_tzif("JST-9", 32_400);
        assert_eq!(tzif_offset(&tokyo, summer), Some(32_400));
        // Before the only transition, the first type applies.
        assert_eq!(tzif_offset(&tokyo, -3_000_000_000), Some(32_400));

        assert_eq!(tzif_offset(b"TZif2", summer), None, "truncated");
        assert_eq!(
            tzif_offset(b"not a zone file at all, really not one", 0),
            None
        );
    }

    #[test]
    fn v1_tzif_files_pick_the_last_transition() {
        let mut b = b"TZif\0".to_vec();
        b.extend([0; 15]);
        for count in [0_u32, 0, 0, 2, 2, 8] {
            b.extend(count.to_be_bytes());
        }
        b.extend(0_i32.to_be_bytes());
        b.extend(1_000_000_i32.to_be_bytes());
        b.extend([0, 1]);
        b.extend(3600_i32.to_be_bytes());
        b.extend([0, 0]);
        b.extend(7200_i32.to_be_bytes());
        b.extend([1, 4]);
        b.extend(b"AAA\0BBB\0");
        assert_eq!(tzif_offset(&b, 10), Some(3600));
        assert_eq!(tzif_offset(&b, 2_000_000), Some(7200));
    }

    #[test]
    fn posix_rules_cover_both_hemispheres() {
        let jan = days_from_civil(2026, 1, 10) * 86_400;
        let jul = days_from_civil(2026, 7, 10) * 86_400;
        let sydney = "AEST-10AEDT,M10.1.0,M4.1.0/3";
        assert_eq!(posix_tz_offset_at(sydney, jan), Some(11 * 3600));
        assert_eq!(posix_tz_offset_at(sydney, jul), Some(10 * 3600));
        let ny = "EST5EDT,M3.2.0,M11.1.0";
        assert_eq!(posix_tz_offset_at(ny, jan), Some(-5 * 3600));
        assert_eq!(posix_tz_offset_at(ny, jul), Some(-4 * 3600));
        assert_eq!(posix_tz_offset_at("<+0530>-5:30", jan), Some(19_800));
        assert_eq!(posix_tz_offset_at("Europe/Berlin", jan), None);
        assert_eq!(year_of_days(days_from_civil(2024, 12, 31)), 2024);
        assert_eq!(year_of_days(days_from_civil(2025, 1, 1)), 2025);
    }

    #[test]
    fn wrapped_minutes_are_measured_not_scored() {
        let report = WrappedReport {
            period: "week".into(),
            total_active_mins: 50,
            total_lines_added: 900,
            top_languages: vec![StatBucket {
                name: "Rust".into(),
                value: 940,
                percent: 100,
                active_mins: 50,
            }],
            top_projects: vec![StatBucket {
                name: "zeile".into(),
                value: 940,
                percent: 100,
                active_mins: 45,
            }],
            daily_activity: vec![
                DailyActivity {
                    day: "2026-12-08".into(),
                    score: 600,
                    active_mins: 5,
                },
                DailyActivity {
                    day: "2026-12-09".into(),
                    score: 340,
                    active_mins: 45,
                },
            ],
            ..WrappedReport::default()
        };
        let info = stats_info(&report);
        assert_eq!(info.minutes, 50);
        assert_eq!(info.daily_minutes, [5, 45]);
        assert_eq!(info.languages[0].minutes, 50);
        assert_eq!(info.projects[0].minutes, 45);
    }
}
