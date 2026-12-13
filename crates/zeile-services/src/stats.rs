//! Local, privacy-first activity statistics and the "Wrapped" summary.
//!
//! Everything lives in one SQLite file under the platform data directory
//! (`$XDG_DATA_HOME/zeile/stats.db` on Linux). Nothing here uploads or shares data.
//! On Unix the directory is kept at mode `0700` and the database (with its `-wal`
//! and `-shm` files) at `0600`, so other local users cannot read the activity log.
//!
//! Recording is best-effort: the `record_*` methods never panic and never return
//! errors to the caller, so the editor can call them from hot paths. Edit, save, and
//! heartbeat events that share a day, hour, project, language, theme, and keymap are
//! coalesced into one row, so the database grows by at most a few rows per hour.
//!
//! Days and hours are computed in UTC shifted by [`StatsStore::set_utc_offset_secs`]
//! (zero by default), because the crate avoids a time-zone dependency.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

const MS_PER_DAY: i64 = 86_400_000;
const MS_PER_HOUR: i64 = 3_600_000;

/// Days in [`WrappedReport::daily_activity`].
pub const DAILY_ACTIVITY_DAYS: i64 = 14;

/// Entries in [`WrappedReport::top_languages`] and [`WrappedReport::top_projects`].
pub const TOP_BUCKETS: usize = 5;

/// The time window of a [`WrappedReport`].
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StatsPeriod {
    Week,
    Month,
    Quarter,
    #[default]
    Year,
    All,
}

impl StatsPeriod {
    pub const ALL: [Self; 5] = [
        Self::Week,
        Self::Month,
        Self::Quarter,
        Self::Year,
        Self::All,
    ];

    /// Parses `week`, `month`, `quarter`, `year`, or `all` (case-insensitive; also
    /// `7d`, `30d`, `90d`, `365d`, `w`, `m`, `q`, `y`).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "week" | "w" | "7d" | "weekly" => Some(Self::Week),
            "month" | "m" | "30d" | "monthly" => Some(Self::Month),
            "quarter" | "q" | "90d" | "quarterly" => Some(Self::Quarter),
            "year" | "y" | "365d" | "yearly" => Some(Self::Year),
            "all" | "all-time" | "alltime" | "ever" => Some(Self::All),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Week => "week",
            Self::Month => "month",
            Self::Quarter => "quarter",
            Self::Year => "year",
            Self::All => "all",
        }
    }

    /// Human-readable heading, e.g. `"This year"`.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Week => "This week",
            Self::Month => "This month",
            Self::Quarter => "This quarter",
            Self::Year => "This year",
            Self::All => "All time",
        }
    }

    /// Length of the window in days, counting today; `None` for [`Self::All`].
    #[must_use]
    pub const fn days(self) -> Option<i64> {
        match self {
            Self::Week => Some(7),
            Self::Month => Some(30),
            Self::Quarter => Some(91),
            Self::Year => Some(365),
            Self::All => None,
        }
    }
}

/// One ranked entry, e.g. a language and its share of activity.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct StatBucket {
    pub name: String,
    /// Activity score (see [`WrappedReport`]); mixes edits, saves, and minutes, so it
    /// is not a duration.
    pub value: u64,
    /// Share of the total score of all buckets, 0–100.
    pub percent: u64,
    /// Measured active time in whole minutes (`SUM(active_secs) / 60`).
    #[serde(default)]
    pub active_mins: u64,
}

/// Activity score of one day, for a sparkline.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct DailyActivity {
    /// `YYYY-MM-DD`.
    pub day: String,
    /// Activity score; not a duration.
    pub score: u64,
    /// Measured active time in whole minutes (`SUM(active_secs) / 60`).
    #[serde(default)]
    pub active_mins: u64,
}

/// The "Wrapped" summary of one [`StatsPeriod`].
///
/// The activity score of a row is `active_secs / 60 + lines_added + lines_removed +
/// saves`; it ranks languages, projects, the peak hour, and the daily sparkline.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct WrappedReport {
    /// [`StatsPeriod::as_str`].
    pub period: String,
    /// [`StatsPeriod::label`].
    pub period_label: String,
    pub total_active_mins: u64,
    pub total_lines_added: u64,
    pub total_lines_removed: u64,
    pub total_saves: u64,
    /// Distinct days with any activity.
    pub active_days: u64,
    /// Longest run of consecutive active days in the period.
    pub streak_days: u64,
    /// Hour of day (0–23) with the highest activity score.
    pub peak_hour: u32,
    pub total_plugin_runs: u64,
    /// Theme with the most active time, or `""` when unknown.
    pub favorite_theme: String,
    /// Keymap with the most active time, or `""` when unknown.
    pub favorite_keymap: String,
    /// At most [`TOP_BUCKETS`] languages, highest score first.
    pub top_languages: Vec<StatBucket>,
    /// At most [`TOP_BUCKETS`] projects, highest score first.
    pub top_projects: Vec<StatBucket>,
    /// The last [`DAILY_ACTIVITY_DAYS`] days, oldest first, including empty days.
    pub daily_activity: Vec<DailyActivity>,
    /// Location of the database, or `":memory:"`.
    pub db_path: String,
}

impl WrappedReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned())
    }
}

/// One activity sample for [`StatsStore::record_event_at`].
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivityEvent {
    pub project: String,
    pub language: String,
    pub lines_added: u64,
    pub lines_removed: u64,
    pub saves: u64,
    pub active_secs: u64,
    /// Empty means "the theme last seen in a heartbeat".
    pub theme: String,
    /// Empty means "the keymap last seen in a heartbeat".
    pub keymap: String,
}

struct Inner {
    conn: Connection,
    /// Theme and keymap from the latest heartbeat, stamped on edits and saves.
    theme: String,
    keymap: String,
    utc_offset_secs: i64,
    last_error: Option<String>,
}

/// The SQLite activity store. `Sync`, so it can be shared through an `Arc`.
pub struct StatsStore {
    inner: Mutex<Inner>,
    db_path: String,
}

impl std::fmt::Debug for StatsStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatsStore")
            .field("db_path", &self.db_path)
            .finish_non_exhaustive()
    }
}

/// `$XDG_DATA_HOME/zeile/stats.db` (or the platform equivalent), or `data/stats.db` in the
/// active isolated environment (`ZEILE_ENVIRONMENT_HOME`, see
/// `zeile_protocol::ENVIRONMENT_HOME_ENV`).
#[must_use]
pub fn default_stats_path() -> Option<PathBuf> {
    std::env::var_os("ZEILE_ENVIRONMENT_HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| home.join("data"))
        .or_else(|| dirs::data_local_dir().map(|d| d.join("zeile")))
        .map(|d| d.join("stats.db"))
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS activity_events (
    id INTEGER PRIMARY KEY,
    ts_ms INTEGER NOT NULL,
    day TEXT NOT NULL,
    hour INTEGER NOT NULL,
    project TEXT NOT NULL,
    language TEXT NOT NULL,
    lines_added INTEGER NOT NULL,
    lines_removed INTEGER NOT NULL,
    saves INTEGER NOT NULL,
    active_secs INTEGER NOT NULL,
    theme TEXT NOT NULL,
    keymap TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS activity_events_day ON activity_events(day);
CREATE INDEX IF NOT EXISTS activity_events_bucket
    ON activity_events(day, hour, project, language);
CREATE TABLE IF NOT EXISTS plugin_events (
    id INTEGER PRIMARY KEY,
    ts_ms INTEGER NOT NULL,
    day TEXT NOT NULL,
    plugin TEXT NOT NULL,
    fuel INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS plugin_events_day ON plugin_events(day);
";

impl StatsStore {
    /// Opens (creating if needed) the store at [`default_stats_path`].
    pub fn open_default() -> Result<Self, String> {
        let path = default_stats_path().ok_or("no local data directory on this platform")?;
        Self::open(&path)
    }

    /// Opens (creating parent directories and the file if needed) the store at `path`.
    ///
    /// On Unix the parent directory gets mode `0700` and the database and its WAL
    /// sidecars `0600`.
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
            restrict_permissions(parent, 0o700)?;
        }
        create_private_file(path)?;
        let conn = Connection::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let store = Self::init(conn, path.display().to_string())?;
        // WAL mode and the schema have now created the sidecar files.
        for p in db_files(path) {
            if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()) {
                restrict_permissions(&p, 0o600)?;
            }
        }
        Ok(store)
    }

    /// A throwaway store for tests and demo scenes.
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        Self::init(conn, ":memory:".to_owned())
    }

    fn init(conn: Connection, db_path: String) -> Result<Self, String> {
        // In-memory databases answer "memory"; that is fine.
        let _: String = conn
            .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        conn.execute_batch("PRAGMA synchronous=NORMAL;")
            .map_err(|e| e.to_string())?;
        conn.busy_timeout(std::time::Duration::from_millis(250))
            .map_err(|e| e.to_string())?;
        conn.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
        Ok(Self {
            inner: Mutex::new(Inner {
                conn,
                theme: String::new(),
                keymap: String::new(),
                utc_offset_secs: 0,
                last_error: None,
            }),
            db_path,
        })
    }

    #[must_use]
    pub fn db_path(&self) -> &str {
        &self.db_path
    }

    /// Shift day and hour bucketing from UTC by this many seconds (e.g. `7200` for
    /// UTC+2). Affects later records and reports.
    pub fn set_utc_offset_secs(&self, secs: i64) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.utc_offset_secs = secs;
        }
    }

    /// The last error a best-effort `record_*` call swallowed, if any.
    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        self.inner.lock().ok().and_then(|i| i.last_error.clone())
    }

    /// Lines changed by an edit. Edits that change nothing are ignored.
    pub fn record_edit(&self, project: &str, language: &str, added: u64, removed: u64) {
        if added == 0 && removed == 0 {
            return;
        }
        self.best_effort(&ActivityEvent {
            project: project.to_owned(),
            language: language.to_owned(),
            lines_added: added,
            lines_removed: removed,
            ..ActivityEvent::default()
        });
    }

    pub fn record_save(&self, project: &str, language: &str) {
        self.best_effort(&ActivityEvent {
            project: project.to_owned(),
            language: language.to_owned(),
            saves: 1,
            ..ActivityEvent::default()
        });
    }

    /// Active time since the previous heartbeat, plus the current theme and keymap
    /// (remembered and stamped on later edits and saves).
    pub fn record_heartbeat(
        &self,
        project: &str,
        language: &str,
        active_secs: u64,
        theme: &str,
        keymap: &str,
    ) {
        self.best_effort(&ActivityEvent {
            project: project.to_owned(),
            language: language.to_owned(),
            active_secs,
            theme: theme.to_owned(),
            keymap: keymap.to_owned(),
            ..ActivityEvent::default()
        });
    }

    /// One plugin export run and the fuel it used.
    pub fn record_plugin_run(&self, plugin: &str, fuel: u64) {
        if let Err(e) = self.record_plugin_run_at(now_ms(), plugin, fuel) {
            self.note_error(e);
        }
    }

    /// [`Self::record_plugin_run`] with an explicit timestamp.
    pub fn record_plugin_run_at(&self, ts_ms: i64, plugin: &str, fuel: u64) -> Result<(), String> {
        let inner = self.inner.lock().map_err(|_| "stats store poisoned")?;
        let (day, _) = day_hour(ts_ms, inner.utc_offset_secs);
        inner
            .conn
            .execute(
                "INSERT INTO plugin_events (ts_ms, day, plugin, fuel) VALUES (?1, ?2, ?3, ?4)",
                params![ts_ms, day, plugin, to_i64(fuel)],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Records `event` at `ts_ms` (Unix milliseconds), merging it into an existing row
    /// for the same day, hour, project, language, theme, and keymap. Empty theme or
    /// keymap take the values of the latest heartbeat; non-empty ones replace them.
    pub fn record_event_at(&self, ts_ms: i64, event: &ActivityEvent) -> Result<(), String> {
        let mut inner = self.inner.lock().map_err(|_| "stats store poisoned")?;
        if !event.theme.is_empty() {
            inner.theme.clone_from(&event.theme);
        }
        if !event.keymap.is_empty() {
            inner.keymap.clone_from(&event.keymap);
        }
        let (day, hour) = day_hour(ts_ms, inner.utc_offset_secs);
        let conn = &inner.conn;
        let existing: Option<i64> = conn
            .query_row(
                "SELECT id FROM activity_events
                 WHERE day = ?1 AND hour = ?2 AND project = ?3 AND language = ?4
                   AND theme = ?5 AND keymap = ?6
                 LIMIT 1",
                params![
                    day,
                    hour,
                    event.project,
                    event.language,
                    inner.theme,
                    inner.keymap
                ],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let counts = [
            to_i64(event.lines_added),
            to_i64(event.lines_removed),
            to_i64(event.saves),
            to_i64(event.active_secs),
        ];
        match existing {
            Some(id) => conn.execute(
                "UPDATE activity_events SET
                    lines_added = lines_added + ?1, lines_removed = lines_removed + ?2,
                    saves = saves + ?3, active_secs = active_secs + ?4
                 WHERE id = ?5",
                params![counts[0], counts[1], counts[2], counts[3], id],
            ),
            None => conn.execute(
                "INSERT INTO activity_events
                    (ts_ms, day, hour, project, language, lines_added, lines_removed,
                     saves, active_secs, theme, keymap)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    ts_ms,
                    day,
                    hour,
                    event.project,
                    event.language,
                    counts[0],
                    counts[1],
                    counts[2],
                    counts[3],
                    inner.theme,
                    inner.keymap
                ],
            ),
        }
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn best_effort(&self, event: &ActivityEvent) {
        if let Err(e) = self.record_event_at(now_ms(), event) {
            self.note_error(e);
        }
    }

    fn note_error(&self, e: String) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.last_error = Some(e);
        }
    }

    /// The summary of `period`, ending today.
    pub fn wrapped(&self, period: StatsPeriod) -> Result<WrappedReport, String> {
        self.wrapped_at(period, now_ms())
    }

    /// [`Self::wrapped`] as if the current time were `now_ms`.
    pub fn wrapped_at(&self, period: StatsPeriod, now_ms: i64) -> Result<WrappedReport, String> {
        let inner = self.inner.lock().map_err(|_| "stats store poisoned")?;
        let today = day_number(now_ms, inner.utc_offset_secs);
        let start_day = period.days().map_or_else(
            || "0000-00-00".to_owned(),
            |days| civil_day(today - (days - 1)),
        );
        let end_day = civil_day(today);
        let conn = &inner.conn;

        let mut stmt = conn
            .prepare(
                "SELECT day, hour, project, language, lines_added, lines_removed, saves,
                        active_secs, theme, keymap
                 FROM activity_events WHERE day >= ?1 AND day <= ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![start_day, end_day], |r| {
                Ok(Row {
                    day: r.get(0)?,
                    hour: r.get(1)?,
                    project: r.get(2)?,
                    language: r.get(3)?,
                    added: from_i64(r.get(4)?),
                    removed: from_i64(r.get(5)?),
                    saves: from_i64(r.get(6)?),
                    active_secs: from_i64(r.get(7)?),
                    theme: r.get(8)?,
                    keymap: r.get(9)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<Row>, _>>()
            .map_err(|e| e.to_string())?;

        let plugin_runs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM plugin_events WHERE day >= ?1 AND day <= ?2",
                params![start_day, end_day],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;

        let mut report = WrappedReport {
            period: period.as_str().to_owned(),
            period_label: period.label().to_owned(),
            total_plugin_runs: from_i64(plugin_runs),
            db_path: self.db_path.clone(),
            ..WrappedReport::default()
        };

        let mut total_secs = 0u64;
        let mut hours = [0u64; 24];
        // Score and active seconds per name.
        let mut languages: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        let mut projects: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        let mut themes: BTreeMap<String, u64> = BTreeMap::new();
        let mut keymaps: BTreeMap<String, u64> = BTreeMap::new();
        let mut days: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        let mut active: BTreeSet<i64> = BTreeSet::new();
        for row in &rows {
            let score = row.score();
            total_secs += row.active_secs;
            report.total_lines_added += row.added;
            report.total_lines_removed += row.removed;
            report.total_saves += row.saves;
            if let Some(slot) = usize::try_from(row.hour)
                .ok()
                .and_then(|h| hours.get_mut(h))
            {
                *slot += score;
            }
            let add = |slot: &mut (u64, u64)| {
                slot.0 += score;
                slot.1 += row.active_secs;
            };
            if !row.language.is_empty() {
                add(languages.entry(row.language.clone()).or_default());
            }
            if !row.project.is_empty() {
                add(projects.entry(row.project.clone()).or_default());
            }
            // Weight favorites by time, with one point per row so edit-only data counts.
            if !row.theme.is_empty() {
                *themes.entry(row.theme.clone()).or_default() += row.active_secs + 1;
            }
            if !row.keymap.is_empty() {
                *keymaps.entry(row.keymap.clone()).or_default() += row.active_secs + 1;
            }
            add(days.entry(row.day.clone()).or_default());
            if let Some(n) = parse_civil_day(&row.day) {
                active.insert(n);
            }
        }
        report.total_active_mins = total_secs / 60;
        report.active_days = active.len() as u64;
        report.streak_days = longest_run(&active);
        report.peak_hour = hours
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(&a.0)))
            .filter(|(_, score)| **score > 0)
            .and_then(|(h, _)| u32::try_from(h).ok())
            .unwrap_or(0);
        report.favorite_theme = top_name(&themes);
        report.favorite_keymap = top_name(&keymaps);
        report.top_languages = buckets(&languages);
        report.top_projects = buckets(&projects);
        report.daily_activity = (0..DAILY_ACTIVITY_DAYS)
            .rev()
            .map(|back| {
                let day = civil_day(today - back);
                let (score, secs) = days.get(&day).copied().unwrap_or_default();
                DailyActivity {
                    day,
                    score,
                    active_mins: secs / 60,
                }
            })
            .collect();
        Ok(report)
    }
}

struct Row {
    day: String,
    hour: i64,
    project: String,
    language: String,
    added: u64,
    removed: u64,
    saves: u64,
    active_secs: u64,
    theme: String,
    keymap: String,
}

impl Row {
    const fn score(&self) -> u64 {
        self.active_secs / 60 + self.added + self.removed + self.saves
    }
}

fn longest_run(days: &BTreeSet<i64>) -> u64 {
    let mut best = 0u64;
    let mut run = 0u64;
    let mut prev: Option<i64> = None;
    for &d in days {
        run = if prev == Some(d - 1) { run + 1 } else { 1 };
        best = best.max(run);
        prev = Some(d);
    }
    best
}

/// The highest-scoring name; ties go to the alphabetically first.
fn top_name(map: &BTreeMap<String, u64>) -> String {
    map.iter()
        .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
        .map(|(k, _)| k.clone())
        .unwrap_or_default()
}

/// Ranks `(score, active_secs)` per name by score.
fn buckets(map: &BTreeMap<String, (u64, u64)>) -> Vec<StatBucket> {
    let total: u64 = map.values().map(|v| v.0).sum();
    let mut list: Vec<(&String, &(u64, u64))> = map.iter().filter(|(_, v)| v.0 > 0).collect();
    list.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(b.0)));
    list.into_iter()
        .take(TOP_BUCKETS)
        .map(|(name, &(value, secs))| StatBucket {
            name: name.clone(),
            value,
            percent: (value * 100 + total / 2).checked_div(total).unwrap_or(0),
            active_mins: secs / 60,
        })
        .collect()
}

/// The database file and its SQLite sidecars.
fn db_files(path: &Path) -> [PathBuf; 3] {
    let with = |suffix: &str| {
        let mut s = path.as_os_str().to_owned();
        s.push(suffix);
        PathBuf::from(s)
    };
    [path.to_path_buf(), with("-wal"), with("-shm")]
}

/// Sets `path`'s Unix permission bits to `mode` (no-op elsewhere).
#[cfg(unix)]
pub(crate) fn restrict_permissions(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("chmod {mode:o} {}: {e}", path.display()))
}

#[cfg(not(unix))]
pub(crate) fn restrict_permissions(_path: &Path, _mode: u32) -> Result<(), String> {
    Ok(())
}

/// Creates `path` as an empty `0600` file if it does not exist, so the database is
/// never briefly readable by others, then forces `0600` on an existing one.
pub(crate) fn create_private_file(path: &Path) -> Result<(), String> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .map_err(|e| format!("create {}: {e}", path.display()))?;
    restrict_permissions(path, 0o600)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn from_i64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

/// Days since 1970-01-01 of `ts_ms` shifted by `offset_secs`.
fn day_number(ts_ms: i64, offset_secs: i64) -> i64 {
    (ts_ms + offset_secs * 1000).div_euclid(MS_PER_DAY)
}

fn day_hour(ts_ms: i64, offset_secs: i64) -> (String, i64) {
    let local = ts_ms + offset_secs * 1000;
    let day = local.div_euclid(MS_PER_DAY);
    let hour = local.rem_euclid(MS_PER_DAY) / MS_PER_HOUR;
    (civil_day(day), hour)
}

/// `YYYY-MM-DD` of a day number (Howard Hinnant's `civil_from_days`).
#[must_use]
pub fn civil_day(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Day number of `YYYY-MM-DD` (inverse of [`civil_day`]).
fn parse_civil_day(s: &str) -> Option<i64> {
    let mut parts = s.splitn(3, '-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-09T00:00:00Z.
    const DAY0: i64 = 20_796 * MS_PER_DAY;

    fn at(day_offset: i64, hour: i64) -> i64 {
        DAY0 + day_offset * MS_PER_DAY + hour * MS_PER_HOUR
    }

    fn edit(project: &str, language: &str, added: u64, removed: u64) -> ActivityEvent {
        ActivityEvent {
            project: project.into(),
            language: language.into(),
            lines_added: added,
            lines_removed: removed,
            ..ActivityEvent::default()
        }
    }

    #[test]
    fn civil_day_round_trips() {
        assert_eq!(civil_day(0), "1970-01-01");
        assert_eq!(civil_day(20_796), "2026-12-09");
        assert_eq!(civil_day(11_016), "2000-02-29");
        for n in [-1000, 0, 59, 60, 11_016, 20_796, 50_000] {
            assert_eq!(parse_civil_day(&civil_day(n)), Some(n));
        }
    }

    #[test]
    fn period_parsing_and_labels() {
        assert_eq!(StatsPeriod::parse("Year"), Some(StatsPeriod::Year));
        assert_eq!(StatsPeriod::parse("7d"), Some(StatsPeriod::Week));
        assert_eq!(StatsPeriod::parse("bogus"), None);
        for p in StatsPeriod::ALL {
            assert_eq!(StatsPeriod::parse(p.as_str()), Some(p));
        }
        assert_eq!(StatsPeriod::All.days(), None);
        assert_eq!(StatsPeriod::Week.label(), "This week");
    }

    #[test]
    fn edits_and_saves_sum_and_coalesce() {
        let s = StatsStore::open_in_memory().unwrap();
        s.record_event_at(at(0, 10), &edit("zeile", "rust", 3, 1))
            .unwrap();
        s.record_event_at(at(0, 10) + 60_000, &edit("zeile", "rust", 2, 0))
            .unwrap();
        s.record_event_at(
            at(0, 10),
            &ActivityEvent {
                saves: 1,
                ..edit("zeile", "rust", 0, 0)
            },
        )
        .unwrap();
        let rows: i64 = s
            .inner
            .lock()
            .unwrap()
            .conn
            .query_row("SELECT COUNT(*) FROM activity_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1, "same bucket coalesces into one row");
        let r = s.wrapped_at(StatsPeriod::Week, at(0, 12)).unwrap();
        assert_eq!(r.total_lines_added, 5);
        assert_eq!(r.total_lines_removed, 1);
        assert_eq!(r.total_saves, 1);
        assert_eq!(r.active_days, 1);
        assert_eq!(r.db_path, ":memory:");
    }

    #[test]
    fn live_recorders_are_best_effort() {
        let s = StatsStore::open_in_memory().unwrap();
        s.record_edit("p", "rust", 0, 0);
        s.record_edit("p", "rust", 4, 2);
        s.record_save("p", "rust");
        s.record_heartbeat("p", "rust", 120, "darkula", "helix");
        s.record_plugin_run("outline", 1234);
        let r = s.wrapped(StatsPeriod::All).unwrap();
        assert_eq!(r.total_lines_added, 4);
        assert_eq!(r.total_saves, 1);
        assert_eq!(r.total_active_mins, 2);
        assert_eq!(r.total_plugin_runs, 1);
        assert_eq!(r.favorite_theme, "darkula");
        assert_eq!(r.favorite_keymap, "helix");
        assert!(s.last_error().is_none());
    }

    #[test]
    fn streaks_count_the_longest_consecutive_run() {
        let s = StatsStore::open_in_memory().unwrap();
        // Active on days -9, -8, -7 (run of 3), -4, -3 (run of 2), and today.
        for d in [-9, -8, -7, -4, -3, 0] {
            s.record_event_at(at(d, 9), &edit("p", "rust", 1, 0))
                .unwrap();
        }
        let r = s.wrapped_at(StatsPeriod::Month, at(0, 23)).unwrap();
        assert_eq!(r.active_days, 6);
        assert_eq!(r.streak_days, 3);
        assert_eq!(r.daily_activity.len(), 14);
        assert_eq!(r.daily_activity[13].day, "2026-12-09");
        assert_eq!(r.daily_activity[13].score, 1);
        assert_eq!(r.daily_activity[12].score, 0);
        assert_eq!(r.daily_activity[4].day, "2026-11-30");
        assert_eq!(r.daily_activity[4].score, 1);
    }

    #[test]
    fn peak_hour_follows_the_highest_score() {
        let s = StatsStore::open_in_memory().unwrap();
        s.record_event_at(at(0, 9), &edit("p", "rust", 5, 0))
            .unwrap();
        s.record_event_at(at(-1, 22), &edit("p", "rust", 40, 0))
            .unwrap();
        s.record_event_at(
            at(-2, 14),
            &ActivityEvent {
                active_secs: 20 * 60,
                ..edit("p", "rust", 0, 0)
            },
        )
        .unwrap();
        let r = s.wrapped_at(StatsPeriod::Week, at(0, 23)).unwrap();
        assert_eq!(r.peak_hour, 22);
        assert_eq!(r.total_active_mins, 20);
    }

    #[test]
    fn utc_offset_shifts_day_and_hour() {
        let s = StatsStore::open_in_memory().unwrap();
        s.set_utc_offset_secs(2 * 3600);
        s.record_event_at(at(0, 23), &edit("p", "rust", 1, 0))
            .unwrap();
        let r = s.wrapped_at(StatsPeriod::Week, at(1, 0)).unwrap();
        assert_eq!(r.peak_hour, 1);
        assert_eq!(r.daily_activity[13].day, "2026-12-10");
        assert_eq!(r.daily_activity[13].score, 1);
    }

    #[test]
    fn languages_and_projects_are_ranked_with_percentages() {
        let s = StatsStore::open_in_memory().unwrap();
        s.record_event_at(at(0, 9), &edit("zeile", "rust", 60, 0))
            .unwrap();
        s.record_event_at(at(0, 9), &edit("zeile", "morrow", 30, 0))
            .unwrap();
        s.record_event_at(at(0, 9), &edit("notes", "markdown", 10, 0))
            .unwrap();
        let r = s.wrapped_at(StatsPeriod::Week, at(0, 10)).unwrap();
        let langs: Vec<(&str, u64, u64)> = r
            .top_languages
            .iter()
            .map(|b| (b.name.as_str(), b.value, b.percent))
            .collect();
        assert_eq!(
            langs,
            [("rust", 60, 60), ("morrow", 30, 30), ("markdown", 10, 10)]
        );
        assert_eq!(r.top_projects[0].name, "zeile");
        assert_eq!(r.top_projects[0].percent, 90);
        assert_eq!(r.top_projects[1].name, "notes");
    }

    #[test]
    fn periods_filter_old_activity() {
        let s = StatsStore::open_in_memory().unwrap();
        s.record_event_at(at(0, 9), &edit("p", "rust", 1, 0))
            .unwrap();
        s.record_event_at(at(-20, 9), &edit("p", "go", 10, 0))
            .unwrap();
        s.record_event_at(at(-400, 9), &edit("p", "c", 100, 0))
            .unwrap();
        s.record_plugin_run_at(at(-20, 9), "outline", 10).unwrap();
        let week = s.wrapped_at(StatsPeriod::Week, at(0, 12)).unwrap();
        assert_eq!(week.total_lines_added, 1);
        assert_eq!(week.total_plugin_runs, 0);
        assert_eq!(week.top_languages.len(), 1);
        let year = s.wrapped_at(StatsPeriod::Year, at(0, 12)).unwrap();
        assert_eq!(year.total_lines_added, 11);
        assert_eq!(year.total_plugin_runs, 1);
        assert_eq!(year.top_languages[0].name, "go");
        let all = s.wrapped_at(StatsPeriod::All, at(0, 12)).unwrap();
        assert_eq!(all.total_lines_added, 111);
        assert_eq!(all.period, "all");
        assert_eq!(all.period_label, "All time");
    }

    #[test]
    fn favorites_track_heartbeat_time_and_stamp_edits() {
        let s = StatsStore::open_in_memory().unwrap();
        let beat = |theme: &str, keymap: &str, secs: u64| ActivityEvent {
            active_secs: secs,
            theme: theme.into(),
            keymap: keymap.into(),
            ..edit("p", "rust", 0, 0)
        };
        s.record_event_at(at(0, 9), &beat("firewatch", "vim", 600))
            .unwrap();
        s.record_event_at(at(0, 10), &beat("darkula", "helix", 3000))
            .unwrap();
        s.record_event_at(at(0, 10), &edit("p", "rust", 2, 0))
            .unwrap();
        let r = s.wrapped_at(StatsPeriod::Week, at(0, 11)).unwrap();
        assert_eq!(r.favorite_theme, "darkula");
        assert_eq!(r.favorite_keymap, "helix");
        let theme_of_edit: String = s
            .inner
            .lock()
            .unwrap()
            .conn
            .query_row(
                "SELECT theme FROM activity_events WHERE lines_added = 2",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(theme_of_edit, "darkula");
    }

    #[test]
    fn empty_store_reports_zeroes_and_json_round_trips() {
        let s = StatsStore::open_in_memory().unwrap();
        let r = s.wrapped_at(StatsPeriod::Year, at(0, 0)).unwrap();
        assert_eq!(r.active_days, 0);
        assert_eq!(r.peak_hour, 0);
        assert!(r.top_languages.is_empty());
        assert_eq!(r.daily_activity.len(), 14);
        let back: WrappedReport = serde_json::from_str(&r.to_json()).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn active_minutes_are_measured_per_bucket_and_day() {
        let s = StatsStore::open_in_memory().unwrap();
        let beat = |project: &str, language: &str, secs: u64| ActivityEvent {
            active_secs: secs,
            ..edit(project, language, 0, 0)
        };
        s.record_event_at(at(0, 9), &beat("zeile", "rust", 30 * 60))
            .unwrap();
        s.record_event_at(at(0, 10), &beat("zeile", "rust", 15 * 60 + 59))
            .unwrap();
        s.record_event_at(at(-1, 10), &beat("notes", "markdown", 5 * 60))
            .unwrap();
        // Many edits but no measured time: a high score, zero minutes.
        s.record_event_at(at(0, 11), &edit("notes", "org", 500, 0))
            .unwrap();
        let r = s.wrapped_at(StatsPeriod::Week, at(0, 12)).unwrap();
        let langs: Vec<(&str, u64, u64)> = r
            .top_languages
            .iter()
            .map(|b| (b.name.as_str(), b.value, b.active_mins))
            .collect();
        assert_eq!(
            langs,
            [("org", 500, 0), ("rust", 45, 45), ("markdown", 5, 5)]
        );
        let zeile = r.top_projects.iter().find(|b| b.name == "zeile").unwrap();
        assert_eq!(zeile.active_mins, 45);
        let notes = r.top_projects.iter().find(|b| b.name == "notes").unwrap();
        assert_eq!((notes.value, notes.active_mins), (505, 5));
        assert_eq!(r.daily_activity[13].active_mins, 45);
        assert_eq!(r.daily_activity[13].score, 545);
        assert_eq!(r.daily_activity[12].active_mins, 5);
        assert_eq!(r.total_active_mins, 50);

        // Reports written before the field existed still parse.
        let old: StatBucket =
            serde_json::from_str(r#"{"name":"rust","value":3,"percent":100}"#).unwrap();
        assert_eq!(old.active_mins, 0);
        let old: DailyActivity = serde_json::from_str(r#"{"day":"2026-12-09","score":3}"#).unwrap();
        assert_eq!(old.active_mins, 0);
    }

    #[cfg(unix)]
    #[test]
    fn file_store_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let dir = crate::test_support::TempDir::new("stats-perm");
        let parent = dir.path().join("zeile");
        let path = parent.join("stats.db");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(&path, b"").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let s = StatsStore::open(&path).unwrap();
        s.record_event_at(at(0, 9), &edit("p", "rust", 1, 0))
            .unwrap();
        assert_eq!(mode(&parent), 0o700);
        assert_eq!(mode(&path), 0o600);
        for sidecar in ["stats.db-wal", "stats.db-shm"] {
            let p = parent.join(sidecar);
            if p.exists() {
                assert_eq!(mode(&p), 0o600, "{sidecar}");
            }
        }
        drop(s);

        let fresh = dir.path().join("new").join("stats.db");
        drop(StatsStore::open(&fresh).unwrap());
        assert_eq!(mode(fresh.parent().unwrap()), 0o700);
        assert_eq!(mode(&fresh), 0o600);
    }

    #[test]
    fn file_store_persists_across_reopen() {
        let dir = crate::test_support::TempDir::new("stats");
        let path = dir.path().join("nested").join("stats.db");
        {
            let s = StatsStore::open(&path).unwrap();
            s.record_event_at(at(0, 9), &edit("p", "rust", 7, 0))
                .unwrap();
        }
        let s = StatsStore::open(&path).unwrap();
        let r = s.wrapped_at(StatsPeriod::Week, at(0, 10)).unwrap();
        assert_eq!(r.total_lines_added, 7);
        assert_eq!(r.db_path, path.display().to_string());
    }
}
