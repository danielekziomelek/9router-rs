//! Usage/activity store. Reads are Go-shaped
//! (9router-go `internal/handlers` usage views over these events);
//! the JSONL persistence below is the pre-A1 format kept as the
//! authoritative store during the A1 dual-write stage.
//!
//! Persistence under `<data_dir>/activity`: append-only month
//! files `events-YYYY-MM.jsonl` (one JSON event per line, mode
//! 0600), per-month day rollups `usage-YYYY-MM.json`, and (A1)
//! `activity.sqlite3`, a rusqlite/bundled-SQLite dual-write store
//! with Go-named tables (`usageHistory`/`usageDaily`/
//! `requestDetails`, DDL-compatible columns; `tokens`/`meta`/
//! daily payloads are 9router-rs shapes and credential columns
//! stay empty — no verbatim content or keys are stored). JSONL
//! is untouched by migration and stays authoritative until the
//! read-switch unit after a device-verified dual-write release;
//! rollback is deleting/renaming the DB or
//! `ROUTER_ACTIVITY_DB=off`. A legacy `<data_dir>/activity.json`
//! is migrated on open and renamed `activity.json.migrated`.
//! Day/month keys are local-time (JS `usageDaily` dateKey
//! behaviour; Go daily is UTC — stated divergence); the local
//! zone is read from `TZ`/`/etc/localtime` (`TZif`).
//!
//! Recorded/diffed/gated in `porting/README.md`
//! (`Stats`/`GetEvents`/`GetInFlight` window logic over imported
//! events at an injected fixed offset). Deliberate divergences:
//! rollups save synchronously on record instead of the original's
//! 5s debounce (same files, more durable), and month-file reads
//! load whole files instead of byte-chunked reverse reads
//! (same results, more memory on huge histories).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const RECENT_CAP: usize = 2000;
const IN_FLIGHT_TTL_MS: i64 = 120_000;
/// Shape version stamped into SQLite `tokens`/`meta`/daily
/// payloads (`_v`) so a future shape change is detectable on
/// read; rows written before the marker read as version 0.
const PAYLOAD_VERSION: i64 = 1;
/// Runtime `busy_timeout` on the dual-write connection. The
/// store mutex is held across `record`, so Go's 5000ms would
/// stall every request path touching the store behind a
/// locked DB; 100ms bounds that stall, then the insert fails,
/// is counted+logged, and the JSONL record stands (Pax A1
/// round 1). Open/backfill keeps 5000ms: the store is not yet
/// shared then.
const DB_BUSY_TIMEOUT_MS: i64 = 100;
const DB_INIT_BUSY_TIMEOUT_MS: i64 = 5000;

#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if shape
fn f64_is_zero(value: &f64) -> bool {
    *value == 0.0
}

/// One completed request (`activity.Event`). Optional numeric
/// fields are `Option` so an explicit 0 (the server records
/// `cachedTokens: 0`) survives JSON encoding while an absent
/// field stays absent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Event {
    pub id: i64,
    pub timestamp: i64,
    /// `"chat"` | `"responses"` | `"anthropic"`.
    pub kind: String,
    pub model: String,
    pub requested_model: String,
    pub upstream: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation_1h_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<i64>,
    /// Priced cost in USD from the same calculation the wire
    /// stamp reads; zero for free/unpriced turns and for
    /// events recorded before pricing landed (serde default
    /// keeps old JSONL readable).
    #[serde(default, skip_serializing_if = "f64_is_zero")]
    pub cost: f64,
    pub duration_ms: i64,
    /// `"ok"` | `"error"`.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub finish_reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub failover_from: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub client: String,
    /// Client API key id that authenticated the request
    /// (1a-ii); empty for local/no-key and pre-1a-ii events.
    /// Failed auth records no event at all, so this is never
    /// set from an unverified presentation.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_key_id: String,
    /// Key name snapshot at serve time, so a deleted key's
    /// history bucket stays labeled.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_key_name: String,
    /// Masked key display snapshot (`sk-a•••1234`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_key_display: String,
}

/// A completed request to record; the store owns id and timestamp
/// (`activity.Input`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Input {
    pub kind: String,
    pub model: String,
    pub requested_model: String,
    pub upstream: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: Option<i64>,
    pub cache_creation_tokens: Option<i64>,
    pub cache_creation_1h_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub cost: f64,
    pub duration_ms: i64,
    pub status: String,
    pub status_code: Option<i64>,
    pub finish_reason: String,
    pub tool_calls: Option<i64>,
    pub failover_from: String,
    pub client: String,
    pub api_key_id: String,
    pub api_key_name: String,
    pub api_key_display: String,
}

/// A live in-flight request (`activity.InFlight`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InFlight {
    pub id: i64,
    pub timestamp: i64,
    pub client: String,
    pub model: String,
    pub requested_model: String,
    pub upstream: String,
}

/// Per-model rollup in [`UsageStats`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelActivity {
    pub requests: i64,
    pub ok: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
}

/// Per-upstream rollup in [`UsageStats`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpstreamActivity {
    pub requests: i64,
    pub ok: i64,
    pub cost: f64,
}

/// The `getUsage()` result served at `/bansos-go/usage`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageStats {
    pub total_requests: i64,
    pub ok_requests: i64,
    pub error_requests: i64,
    pub total_input_tokens: i64,
    pub total_output_tokens: i64,
    pub total_cached_tokens: i64,
    pub total_cost: f64,
    pub failover_count: i64,
    pub avg_duration_ms: i64,
    pub per_model: BTreeMap<String, ModelActivity>,
    pub per_upstream: BTreeMap<String, UpstreamActivity>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct DayBucket {
    requests: i64,
    ok: i64,
    error: i64,
    failover: i64,
    input_tokens: i64,
    output_tokens: i64,
    cached_tokens: i64,
    cost: f64,
    duration_ms: i64,
    per_model: BTreeMap<String, ModelActivity>,
    per_upstream: BTreeMap<String, UpstreamActivity>,
}

#[derive(Debug, Serialize, Deserialize)]
struct MonthRollup {
    version: i64,
    days: BTreeMap<String, Option<DayBucket>>,
}

/// Local timezone for day/month keys: a fixed offset, or `TZif`
/// transitions read from the system zoneinfo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tz {
    /// Fixed offset east of UTC, in seconds.
    Fixed(i32),
    /// `(transition unix seconds, offset seconds)` sorted, plus
    /// the offset before the first transition.
    Zone {
        transitions: Vec<(i64, i32)>,
        initial: i32,
    },
}

impl Tz {
    /// A fixed-offset zone (the recording injects these).
    #[must_use]
    pub const fn fixed(offset_seconds: i32) -> Self {
        Self::Fixed(offset_seconds)
    }

    /// The process local zone: `TZ` env (zone name, `:path`, or a
    /// POSIX `NAMEoffset` string without DST rules), else
    /// `/etc/localtime`, else UTC. `TZ=""` is UTC, as in Go.
    #[must_use]
    pub fn local() -> Self {
        match std::env::var_os("TZ") {
            None => Self::from_tzif_file(Path::new("/etc/localtime")).unwrap_or(Self::Fixed(0)),
            Some(value) => {
                let value = value.to_string_lossy().into_owned();
                if value.is_empty() {
                    return Self::Fixed(0);
                }
                let name = value.strip_prefix(':').unwrap_or(&value);
                if name.starts_with('/') {
                    if let Some(tz) = Self::from_tzif_file(Path::new(name)) {
                        return tz;
                    }
                } else {
                    for dir in [
                        "/usr/share/zoneinfo",
                        "/usr/share/lib/zoneinfo",
                        "/system/usr/share/zoneinfo",
                    ] {
                        if let Some(tz) = Self::from_tzif_file(&Path::new(dir).join(name)) {
                            return tz;
                        }
                    }
                }
                parse_posix_tz(name).unwrap_or(Self::Fixed(0))
            }
        }
    }

    fn from_tzif_file(path: &Path) -> Option<Self> {
        parse_tzif(&std::fs::read(path).ok()?)
    }

    /// Offset east of UTC, in seconds, at a unix-ms instant.
    #[must_use]
    pub fn offset_at(&self, ts_ms: i64) -> i64 {
        match self {
            Self::Fixed(offset) => i64::from(*offset),
            Self::Zone {
                transitions,
                initial,
            } => {
                let secs = ts_ms.div_euclid(1000);
                let mut offset = *initial;
                for (at, next) in transitions {
                    if secs < *at {
                        break;
                    }
                    offset = *next;
                }
                i64::from(offset)
            }
        }
    }

    pub(crate) fn day_start_ms(&self, year: i64, month: u32, day: u32) -> i64 {
        let civil = days_from_civil(year, month, day) * 86_400_000;
        // Local midnight: refine once so a DST transition near
        // midnight uses the offset in effect at midnight.
        let guess = civil - self.offset_at(civil) * 1000;
        civil - self.offset_at(guess) * 1000
    }
}

/// POSIX `TZ` without DST rules: `WIB-7`, `EST5`, `<+07>-7`,
/// `CST-8:30`. The offset sign is inverted (hours west of UTC).
fn parse_posix_tz(value: &str) -> Option<Tz> {
    let rest = if let Some(stripped) = value.strip_prefix('<') {
        let end = stripped.find('>')?;
        &stripped[end + 1..]
    } else {
        value.trim_start_matches(|c: char| c.is_ascii_alphabetic())
    };
    if rest.is_empty() || rest.len() == value.len() {
        return None;
    }
    let (sign, digits) = match rest.strip_prefix('-') {
        Some(digits) => (1_i64, digits),
        None => (-1_i64, rest.strip_prefix('+').unwrap_or(rest)),
    };
    let mut parts = digits.split(':');
    let hours: i64 = parts.next()?.parse().ok()?;
    let minutes: i64 = parts.next().map_or(Some(0), |p| p.parse().ok())?;
    let seconds: i64 = parts.next().map_or(Some(0), |p| p.parse().ok())?;
    if hours > 24 || minutes > 59 || seconds > 59 {
        return None;
    }
    let offset = sign * (hours * 3600 + minutes * 60 + seconds);
    Some(Tz::Fixed(i32::try_from(offset).ok()?))
}

/// Parse a `TZif` file (v1/v2/v3) into transitions + offsets.
fn parse_tzif(data: &[u8]) -> Option<Tz> {
    fn u32_at(data: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
    }
    fn i32_at(data: &[u8], at: usize) -> Option<i32> {
        Some(i32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
    }
    if data.get(..4)? != b"TZif" {
        return None;
    }
    let version = *data.get(4)?;
    // Header counts: isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt.
    let counts = |at: usize| -> Option<[usize; 6]> {
        let mut out = [0_usize; 6];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = usize::try_from(u32_at(data, at + 20 + i * 4)?).ok()?;
        }
        Some(out)
    };
    let block_len = |c: [usize; 6], wide: bool| {
        c[3] * if wide { 8 } else { 4 } // transition times
            + c[3] // transition type indices
            + c[4] * 6 // ttinfo records
            + c[5] // abbreviation chars
            + c[2] * if wide { 12 } else { 8 } // leap records
            + c[1] // std/wall indicators
            + c[0] // UT indicators
    };
    let first = counts(0)?;
    let (header, wide) = if version == 0 || version == b'1' {
        (0, false)
    } else {
        (44 + block_len(first, false), true)
    };
    let c = counts(header)?;
    let mut at = header + 44;
    let timecnt = c[3];
    let typecnt = c[4];
    if typecnt == 0 {
        return None;
    }
    let mut times = Vec::with_capacity(timecnt);
    for _ in 0..timecnt {
        if wide {
            times.push(i64::from_be_bytes(data.get(at..at + 8)?.try_into().ok()?));
            at += 8;
        } else {
            times.push(i64::from(i32_at(data, at)?));
            at += 4;
        }
    }
    let indices: Vec<usize> = data
        .get(at..at + timecnt)?
        .iter()
        .map(|b| usize::from(*b))
        .collect();
    at += timecnt;
    let mut offsets = Vec::with_capacity(typecnt);
    let mut is_dst = Vec::with_capacity(typecnt);
    for _ in 0..typecnt {
        offsets.push(i32_at(data, at)?);
        is_dst.push(*data.get(at + 4)? != 0);
        at += 6;
    }
    let initial = offsets
        .iter()
        .zip(&is_dst)
        .find(|(_, dst)| !**dst)
        .map_or(offsets[0], |(offset, _)| *offset);
    let transitions = times
        .into_iter()
        .zip(indices)
        .map(|(time, index)| (time, *offsets.get(index).unwrap_or(&initial)))
        .collect();
    Some(Tz::Zone {
        transitions,
        initial,
    })
}

/// Days since 1970-01-01 for a civil date (Howard Hinnant's
/// algorithm), and its inverse.
pub(crate) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if month <= 2 { y + 1 } else { y },
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

pub(crate) fn local_civil(tz: &Tz, ts_ms: i64) -> (i64, u32, u32) {
    let local_ms = ts_ms.wrapping_add(tz.offset_at(ts_ms) * 1000);
    civil_from_days(local_ms.div_euclid(86_400_000))
}

fn month_key_of(tz: &Tz, ts_ms: i64) -> String {
    let (year, month, _) = local_civil(tz, ts_ms);
    format!("{year}-{month:02}")
}

fn day_key_of(tz: &Tz, ts_ms: i64) -> String {
    let (year, month, day) = local_civil(tz, ts_ms);
    format!("{year}-{month:02}-{day:02}")
}

pub(crate) fn day_start_of(tz: &Tz, ts_ms: i64) -> i64 {
    let (year, month, day) = local_civil(tz, ts_ms);
    tz.day_start_ms(year, month, day)
}

/// `windowStart`: `"all"` is 0, `"today"` local midnight,
/// `"7d"`/`"30d"` that many local days including today, anything
/// else 60d (the original's else-branch; the server defaults a
/// missing window to `"all"`).
#[must_use]
pub fn window_start(tz: &Tz, window: &str, now_ms: i64) -> i64 {
    match window {
        "all" => return 0,
        "today" => return day_start_of(tz, now_ms),
        _ => {}
    }
    let days: i64 = match window {
        "7d" => 7,
        "30d" => 30,
        _ => 60,
    };
    day_start_of(tz, now_ms.wrapping_sub((days - 1) * 24 * 60 * 60 * 1000))
}

fn parse_day_start(tz: &Tz, day: &str) -> Option<i64> {
    let mut parts = day.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let date: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&date) {
        return None;
    }
    // Go time.ParseInLocation rejects out-of-range dates such as
    // Feb 30; round-trip to check.
    let start = tz.day_start_ms(year, month, date);
    if local_civil(tz, start) != (year, month, date) {
        return None;
    }
    Some(start)
}

/// The activity store (`activity.Store`). Not internally locked;
/// the server wraps it in a mutex.
pub struct ActivityStore {
    dir: PathBuf,
    activity_dir: PathBuf,
    recent: Vec<Event>,
    days: BTreeMap<String, DayBucket>,
    dirty_months: BTreeSet<String>,
    in_flight: HashMap<i64, InFlight>,
    in_flight_seq: Vec<i64>,
    next_id: i64,
    next_flight_id: i64,
    tz: Tz,
    /// Unparseable persisted lines in the latest full scan
    /// (A1: counted distinctly, never silent loss).
    corrupt_lines: std::cell::Cell<usize>,
    /// A1 dual-write SQLite connection; `None` when disabled
    /// (`ROUTER_ACTIVITY_DB=off`) or the DB could not open —
    /// JSONL remains authoritative either way.
    db: Option<rusqlite::Connection>,
    db_state: String,
    db_write_failures: usize,
}

/// A1 reconciliation snapshot for doctor / database stats.
#[derive(Debug, Clone, Default)]
pub struct DbReport {
    pub state: String,
    pub path: PathBuf,
    pub sqlite_version: String,
    pub history_rows: i64,
    pub detail_rows: i64,
    pub daily_rows: i64,
    pub jsonl_events: usize,
    pub corrupt_lines: usize,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub reconciled: bool,
    pub backups: usize,
    pub write_failures: usize,
    pub size_bytes: u64,
    pub reclaimable_bytes: u64,
}

impl ActivityStore {
    /// Open the store rooted at `dir` (the data dir): ensures the
    /// directory, loads rollups, migrates a legacy
    /// `activity.json`, and loads the recent ring.
    #[must_use]
    pub fn open(dir: &Path) -> Self {
        Self::open_with_tz(dir, Tz::local())
    }

    /// [`Self::open`] with an injected zone (tests, recording).
    #[must_use]
    pub fn open_with_tz(dir: &Path, tz: Tz) -> Self {
        let mut store = Self {
            dir: dir.to_path_buf(),
            activity_dir: dir.join("activity"),
            recent: Vec::new(),
            days: BTreeMap::new(),
            dirty_months: BTreeSet::new(),
            in_flight: HashMap::new(),
            in_flight_seq: Vec::new(),
            next_id: 1,
            next_flight_id: 1,
            tz,
            corrupt_lines: std::cell::Cell::new(0),
            db: None,
            db_state: "absent".to_string(),
            db_write_failures: 0,
        };
        let _ = std::fs::create_dir_all(&store.dir);
        store.load_rollups();
        store.migrate_legacy_file();
        store.load_recent();
        store.init_db();
        store
    }

    fn events_file(&self, month: &str) -> PathBuf {
        self.activity_dir.join(format!("events-{month}.jsonl"))
    }

    fn rollup_file(&self, month: &str) -> PathBuf {
        self.activity_dir.join(format!("usage-{month}.json"))
    }

    fn list_files(&self, prefix: &str, suffix: &str) -> Vec<PathBuf> {
        let mut names: Vec<String> = std::fs::read_dir(&self.activity_dir).map_or_else(
            |_| Vec::new(),
            |entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| name.starts_with(prefix) && name.ends_with(suffix))
                    .collect()
            },
        );
        names.sort();
        names
            .into_iter()
            .map(|name| self.activity_dir.join(name))
            .collect()
    }

    fn load_rollups(&mut self) {
        for file in self.list_files("usage-", ".json") {
            let Ok(data) = std::fs::read(&file) else {
                continue;
            };
            let Ok(parsed) = serde_json::from_slice::<MonthRollup>(&data) else {
                continue; // a corrupt rollup only costs the fast path
            };
            for (day, bucket) in parsed.days {
                if let Some(bucket) = bucket {
                    self.days.insert(day, bucket);
                }
            }
        }
    }

    fn migrate_legacy_file(&mut self) {
        #[derive(Deserialize)]
        struct Legacy {
            events: Option<Vec<Event>>,
        }
        let legacy = self.dir.join("activity.json");
        let Ok(data) = std::fs::read(&legacy) else {
            return;
        };
        let Ok(raw) = serde_json::from_slice::<Legacy>(&data) else {
            return; // a corrupt old file is left for a manual look
        };
        if let Some(events) = raw.events {
            self.import_events(events, false);
        }
        let _ = std::fs::rename(&legacy, self.dir.join("activity.json.migrated"));
    }

    fn load_recent(&mut self) {
        let mut tail = self.read_from_disk(RECENT_CAP, 0, i64::MAX);
        tail.reverse(); // read_from_disk is newest-first
        if let Some(last) = tail.last()
            && last.id + 1 > self.next_id
        {
            self.next_id = last.id + 1;
        }
        self.recent = tail;
    }

    fn append_event(&self, event: &Event) {
        let Some(line) = go_marshal(event) else {
            return;
        };
        // A failed append only loses history detail; the rollup
        // has the event.
        if std::fs::create_dir_all(&self.activity_dir).is_err() {
            return;
        }
        let file = self.events_file(&month_key_of(&self.tz, event.timestamp));
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        match options.open(&file) {
            Ok(mut handle) => {
                use std::io::Write as _;
                if let Err(error) = writeln!(handle, "{line}") {
                    tracing::warn!(%error, file = %file.display(), "activity append failed");
                }
            }
            Err(error) => {
                tracing::warn!(%error, file = %file.display(), "activity append failed");
            }
        }
    }

    fn add_to_rollup(&mut self, event: &Event) {
        let day = day_key_of(&self.tz, event.timestamp);
        let bucket = self.days.entry(day).or_default();
        bucket.requests = bucket.requests.wrapping_add(1);
        if event.status == "ok" {
            bucket.ok = bucket.ok.wrapping_add(1);
        } else {
            bucket.error = bucket.error.wrapping_add(1);
        }
        if !event.failover_from.is_empty() {
            bucket.failover = bucket.failover.wrapping_add(1);
        }
        let cached = event.cached_tokens.unwrap_or(0);
        bucket.input_tokens = bucket.input_tokens.wrapping_add(event.input_tokens);
        bucket.output_tokens = bucket.output_tokens.wrapping_add(event.output_tokens);
        bucket.cached_tokens = bucket.cached_tokens.wrapping_add(cached);
        bucket.cost += event.cost;
        bucket.duration_ms = bucket.duration_ms.wrapping_add(event.duration_ms);

        let model = bucket.per_model.entry(event.model.clone()).or_default();
        model.requests = model.requests.wrapping_add(1);
        if event.status == "ok" {
            model.ok = model.ok.wrapping_add(1);
        }
        model.input_tokens = model.input_tokens.wrapping_add(event.input_tokens);
        model.output_tokens = model.output_tokens.wrapping_add(event.output_tokens);
        model.cached_tokens = model.cached_tokens.wrapping_add(cached);
        model.cost += event.cost;

        let upstream = bucket
            .per_upstream
            .entry(event.upstream.clone())
            .or_default();
        upstream.requests = upstream.requests.wrapping_add(1);
        if event.status == "ok" {
            upstream.ok = upstream.ok.wrapping_add(1);
        }
        upstream.cost += event.cost;

        self.dirty_months
            .insert(month_key_of(&self.tz, event.timestamp));
    }

    fn save_rollups(&mut self) {
        if self.dirty_months.is_empty() {
            return;
        }
        let months: Vec<String> = std::mem::take(&mut self.dirty_months).into_iter().collect();
        for month in months {
            let days: BTreeMap<String, Option<DayBucket>> = self
                .days
                .iter()
                .filter(|(day, _)| day.starts_with(&month))
                .map(|(day, bucket)| (day.clone(), Some(bucket.clone())))
                .collect();
            let rollup = MonthRollup { version: 1, days };
            if write_json_atomic(&self.rollup_file(&month), &rollup).is_err() {
                self.dirty_months.insert(month);
            }
        }
    }

    /// Write pending rollups now (record already saves
    /// synchronously; this covers import/clear paths).
    pub fn flush(&mut self) {
        self.save_rollups();
    }

    /// Record one completed request; the store owns id and
    /// timestamp (`now_ms` is the completion time).
    pub fn record(&mut self, input: Input, now_ms: i64) {
        let event = Event {
            id: self.next_id,
            timestamp: now_ms,
            kind: input.kind,
            model: input.model,
            requested_model: input.requested_model,
            upstream: input.upstream,
            input_tokens: input.input_tokens,
            output_tokens: input.output_tokens,
            cached_tokens: input.cached_tokens,
            cache_creation_tokens: input.cache_creation_tokens,
            cache_creation_1h_tokens: input.cache_creation_1h_tokens,
            reasoning_tokens: input.reasoning_tokens,
            cost: input.cost,
            duration_ms: input.duration_ms,
            status: input.status,
            status_code: input.status_code,
            finish_reason: input.finish_reason,
            tool_calls: input.tool_calls,
            failover_from: input.failover_from,
            client: input.client,
            api_key_id: input.api_key_id,
            api_key_name: input.api_key_name,
            api_key_display: input.api_key_display,
        };
        self.next_id += 1;
        self.recent.push(event.clone());
        if self.recent.len() > 2 * RECENT_CAP {
            // Amortized trim, as in the original.
            self.recent = self.recent.split_off(self.recent.len() - RECENT_CAP);
        }
        self.add_to_rollup(&event);
        self.append_event(&event);
        self.db_insert(&event);
        self.save_rollups();
    }

    /// Up to `limit` events newest-first with timestamp >= start
    /// and id < `below_id`, stopping at the first older event.
    fn read_from_disk(&self, limit: usize, start: i64, below_id: i64) -> Vec<Event> {
        let mut out = Vec::new();
        if limit == 0 {
            return out;
        }
        for file in self.list_files("events-", ".jsonl").into_iter().rev() {
            let Ok(data) = std::fs::read(&file) else {
                continue;
            };
            let text = String::from_utf8_lossy(&data);
            let mut stop = false;
            for line in text.split('\n').rev() {
                if line.is_empty() {
                    continue;
                }
                let Some(event) = parse_event_line(line) else {
                    continue; // corrupt counted by full scans only
                };
                if event.id >= below_id {
                    continue;
                }
                if event.timestamp < start {
                    stop = true;
                    break;
                }
                out.push(event);
                if out.len() >= limit {
                    stop = true;
                    break;
                }
            }
            if stop {
                return out;
            }
        }
        out
    }

    /// Unparseable persisted event lines seen since open.
    /// A1 migration must reconcile this count, never skip
    /// silently.
    #[must_use]
    pub fn corrupt_lines(&self) -> usize {
        self.corrupt_lines.get()
    }

    /// Up to `limit` events in `window`, newest first.
    #[must_use]
    pub fn get_events(&self, limit: i64, window: &str, now_ms: i64) -> Vec<Event> {
        let start = window_start(&self.tz, window, now_ms);
        if limit <= 0 {
            return Vec::new();
        }
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut local = Vec::new();
        for event in self.recent.iter().rev() {
            if local.len() >= limit {
                break;
            }
            if event.timestamp >= start {
                local.push(event.clone());
            }
        }
        if local.len() >= limit || self.recent.len() < RECENT_CAP {
            return local;
        }
        // The window reaches past the ring: fill from month files.
        let oldest = &self.recent[0];
        let mut rest = self.read_from_disk(limit - local.len(), start, oldest.id);
        rest.extend(local);
        rest
    }

    /// Every persisted event, oldest first (backup export; the
    /// backup endpoint itself is not ported yet).
    #[must_use]
    pub fn get_all_events(&self) -> Vec<Event> {
        let (all, corrupt) = self.scan_events();
        self.corrupt_lines.set(corrupt);
        all
    }

    /// Full JSONL scan: valid events oldest-first plus the
    /// distinct corrupt-line count (quarantined, never dropped
    /// silently; the lines stay on disk untouched).
    fn scan_events(&self) -> (Vec<Event>, usize) {
        let mut all = Vec::new();
        let mut corrupt = 0_usize;
        for file in self.list_files("events-", ".jsonl") {
            if let Ok(data) = std::fs::read(&file) {
                let text = String::from_utf8_lossy(&data);
                for line in text.split('\n') {
                    if line.is_empty() {
                        continue;
                    }
                    if let Some(event) = parse_event_line(line) {
                        all.push(event);
                    } else {
                        corrupt += 1;
                    }
                }
            }
        }
        all.sort_by_key(|event| event.id);
        (all, corrupt)
    }

    /// Register an in-flight request (its id is ignored) and
    /// return the id for [`Self::end_request`].
    pub fn start_request(&mut self, mut request: InFlight) -> i64 {
        let id = self.next_flight_id;
        self.next_flight_id += 1;
        request.id = id;
        self.in_flight.insert(id, request);
        self.in_flight_seq.push(id);
        id
    }

    /// Remove an in-flight request.
    pub fn end_request(&mut self, id: i64) {
        self.in_flight.remove(&id);
    }

    /// Live in-flight requests, pruning entries older than 120s.
    pub fn get_in_flight(&mut self, now_ms: i64) -> Vec<InFlight> {
        let mut out = Vec::new();
        let mut seq = Vec::with_capacity(self.in_flight_seq.len());
        for id in std::mem::take(&mut self.in_flight_seq) {
            let Some(request) = self.in_flight.get(&id) else {
                continue;
            };
            if now_ms.wrapping_sub(request.timestamp) > IN_FLIGHT_TTL_MS {
                self.in_flight.remove(&id);
                continue;
            }
            seq.push(id);
            out.push(request.clone());
        }
        self.in_flight_seq = seq;
        out
    }

    /// Wipe all activity (memory and disk) and reset the id
    /// sequence. In-flight requests are kept, as in the original.
    ///
    /// # Errors
    /// The remove error, when the activity directory cannot go.
    pub fn clear(&mut self) -> std::io::Result<()> {
        self.recent.clear();
        self.days.clear();
        self.dirty_months.clear();
        self.next_id = 1;
        if let Some(conn) = &self.db
            && let Err(error) = conn.execute_batch(
                "DELETE FROM usageHistory; DELETE FROM requestDetails; DELETE FROM usageDaily",
            )
        {
            self.db_write_failures += 1;
            tracing::warn!(%error, "activity db clear failed");
        }
        // Remove JSONL/rollups only; the DB file stays (emptied
        // above) so dual-write continues without a re-backfill.
        let mut result = Ok(());
        for file in self
            .list_files("events-", ".jsonl")
            .into_iter()
            .chain(self.list_files("usage-", ".json"))
        {
            if let Err(error) = std::fs::remove_file(&file) {
                result = Err(error);
            }
        }
        let _ = std::fs::create_dir_all(&self.dir);
        match result {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Go os.RemoveAll on a missing path is nil.
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Merge backup events, deduping by id; `replace` wipes
    /// first. Returns how many were accepted.
    pub fn import_events(&mut self, incoming: Vec<Event>, replace: bool) -> i64 {
        let valid: Vec<Event> = incoming
            .into_iter()
            .filter(|event| event.status == "ok" || event.status == "error")
            .collect();
        if replace {
            let _ = self.clear();
        }
        let mut seen: BTreeSet<i64> = self.get_all_events().into_iter().map(|e| e.id).collect();
        let mut by_month: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut accepted: Vec<Event> = Vec::new();
        for event in valid {
            let mut id = event.id;
            if id == 0 {
                id = self.next_id;
                self.next_id += 1;
            }
            if seen.contains(&id) {
                continue;
            }
            seen.insert(id);
            let mut materialized = event;
            materialized.id = id;
            if materialized.cached_tokens == Some(0) {
                materialized.cached_tokens = None; // Number(...) || undefined
            }
            let month = month_key_of(&self.tz, materialized.timestamp);
            if let Some(line) = go_marshal(&materialized) {
                by_month.entry(month).or_default().push(line);
            }
            self.add_to_rollup(&materialized);
            if materialized.id >= self.next_id {
                self.next_id = materialized.id + 1;
            }
            accepted.push(materialized);
        }
        for (month, lines) in by_month {
            // Keep the in-memory view working when the disk write
            // fails.
            if std::fs::create_dir_all(&self.activity_dir).is_err() {
                continue;
            }
            let mut options = std::fs::OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            if let Ok(mut handle) = options.open(self.events_file(&month)) {
                use std::io::Write as _;
                for line in lines {
                    let _ = writeln!(handle, "{line}");
                }
            }
        }
        for event in &accepted {
            self.db_insert(event);
        }
        let count = i64::try_from(accepted.len()).unwrap_or(i64::MAX);
        if !accepted.is_empty() {
            self.recent.extend(accepted);
            self.recent.sort_by_key(|event| event.id);
            if self.recent.len() > RECENT_CAP {
                self.recent = self.recent.split_off(self.recent.len() - RECENT_CAP);
            }
            self.save_rollups();
        }
        count
    }

    /// `(count, oldest_ms, newest_ms)` over every persisted
    /// event (database stats).
    #[must_use]
    pub fn inventory(&self) -> (usize, Option<i64>, Option<i64>) {
        let events = self.get_all_events();
        (
            events.len(),
            events.iter().map(|event| event.timestamp).min(),
            events.iter().map(|event| event.timestamp).max(),
        )
    }

    /// Prune events older than `cutoff_ms` (database
    /// prune/prune-usage): rewrites the month files, rebuilds
    /// rollups and the recent ring. `dry_run` only counts.
    /// Returns `(pruned, carried_tokens)` where carried is
    /// the pruned input+output token total.
    pub fn prune_before(&mut self, cutoff_ms: i64, dry_run: bool) -> (usize, i64) {
        let events = self.get_all_events();
        let (kept, pruned): (Vec<Event>, Vec<Event>) = events
            .into_iter()
            .partition(|event| event.timestamp >= cutoff_ms);
        let carried: i64 = pruned
            .iter()
            .map(|event| event.input_tokens.saturating_add(event.output_tokens))
            .sum();
        if dry_run || pruned.is_empty() {
            return (pruned.len(), carried);
        }
        // Rewrite month files from the kept set.
        for file in self.list_files("events-", ".jsonl") {
            let _ = std::fs::remove_file(file);
        }
        for file in self.list_files("usage-", ".json") {
            let _ = std::fs::remove_file(file);
        }
        self.days.clear();
        self.dirty_months.clear();
        let mut by_month: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for event in &kept {
            self.add_to_rollup(event);
            if let Some(line) = go_marshal(event) {
                by_month
                    .entry(month_key_of(&self.tz, event.timestamp))
                    .or_default()
                    .push(line);
            }
        }
        for (month, lines) in by_month {
            if std::fs::create_dir_all(&self.activity_dir).is_err() {
                continue;
            }
            let mut options = std::fs::OpenOptions::new();
            options.create(true).write(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            if let Ok(mut handle) = options.open(self.events_file(&month)) {
                use std::io::Write as _;
                for line in lines {
                    let _ = writeln!(handle, "{line}");
                }
            }
        }
        self.recent = kept;
        if self.recent.len() > RECENT_CAP {
            self.recent = self.recent.split_off(self.recent.len() - RECENT_CAP);
        }
        if let Some(conn) = &self.db {
            let cutoff_text = rfc3339_ms(cutoff_ms);
            let day = day_key_of(&self.tz, cutoff_ms);
            let deleted = conn
                .execute(
                    "DELETE FROM usageHistory WHERE timestamp < ?1",
                    rusqlite::params![cutoff_text],
                )
                .and_then(|_| {
                    conn.execute(
                        "DELETE FROM requestDetails WHERE timestamp < ?1",
                        rusqlite::params![cutoff_text],
                    )
                })
                .and_then(|_| {
                    conn.execute(
                        "DELETE FROM usageDaily WHERE dateKey < ?1",
                        rusqlite::params![day],
                    )
                });
            if let Err(error) = deleted {
                self.db_write_failures += 1;
                tracing::warn!(%error, "activity db prune failed");
            }
            // Daily rows for kept days are rebuilt from rollups.
            for (day, bucket) in &self.days {
                let data = daily_payload(bucket);
                let _ = conn.execute(
                    "INSERT INTO usageDaily(dateKey,data) VALUES(?1,?2)                      ON CONFLICT(dateKey) DO UPDATE SET data=excluded.data",
                    rusqlite::params![day, data],
                );
            }
        }
        self.save_rollups();
        (pruned.len(), carried)
    }

    // ---------- A1 rusqlite dual-write store ----------

    fn db_file(&self) -> PathBuf {
        self.activity_dir.join("activity.sqlite3")
    }

    /// Open/create the SQLite store, backfill from JSONL
    /// idempotently (one transaction; crash = rollback, next
    /// open resumes), and reconcile counts/sums. JSONL files
    /// are never modified here. Failure leaves JSONL
    /// authoritative and is surfaced via `db_state`/doctor,
    /// never a silent empty store.
    fn init_db(&mut self) {
        if std::env::var_os("ROUTER_ACTIVITY_DB").is_some_and(|v| v == "off") {
            self.db_state = "disabled (ROUTER_ACTIVITY_DB=off)".to_string();
            return;
        }
        let _ = std::fs::create_dir_all(&self.activity_dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(
                &self.activity_dir,
                std::fs::Permissions::from_mode(0o700),
            );
        }
        let file = self.db_file();
        let fresh = !file.exists();
        if fresh {
            self.backup_jsonl();
        }
        match open_activity_db(&file) {
            Ok(mut conn) => {
                let (events, corrupt) = self.scan_events();
                self.corrupt_lines.set(corrupt);
                match backfill_db(&mut conn, &events, &self.days) {
                    Ok(()) => {
                        // Bound the record-path lock stall (see
                        // DB_BUSY_TIMEOUT_MS) now the store is
                        // about to be shared under its mutex.
                        match conn
                            .execute_batch(&format!("PRAGMA busy_timeout={DB_BUSY_TIMEOUT_MS}"))
                        {
                            Ok(()) => {
                                self.db = Some(conn);
                                self.db_state = "dual-write".to_string();
                            }
                            Err(error) => {
                                tracing::warn!(%error, "activity db busy_timeout failed; JSONL authoritative");
                                self.db_state = format!("error: busy_timeout failed: {error}");
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "activity db backfill failed; JSONL authoritative");
                        self.db_state = format!("error: backfill failed: {error}");
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, file = %file.display(), "activity db open failed; JSONL authoritative");
                self.db_state = format!("error: {error}");
            }
        }
        chmod_db_files(&file);
    }

    /// Numbered 0600 backups of the JSONL month files before
    /// first DB creation; retention bound = 3 newest per file.
    fn backup_jsonl(&self) {
        let dir = self.activity_dir.join("backups");
        for file in self.list_files("events-", ".jsonl") {
            let Some(name) = file.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            if std::fs::create_dir_all(&dir).is_err() {
                return;
            }
            let mut n = 1;
            while dir.join(format!("{name}.bak{n}")).exists() {
                n += 1;
            }
            let dest = dir.join(format!("{name}.bak{n}"));
            if std::fs::copy(&file, &dest).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o600));
                }
            }
            // Retention: keep the 3 newest numbered backups.
            let mut backups: Vec<PathBuf> = std::fs::read_dir(&dir).map_or_else(
                |_| Vec::new(),
                |entries| {
                    entries
                        .filter_map(Result::ok)
                        .map(|e| e.path())
                        .filter(|path| {
                            path.file_name().is_some_and(|f| {
                                f.to_string_lossy().starts_with(&format!("{name}.bak"))
                            })
                        })
                        .collect()
                },
            );
            backups.sort();
            while backups.len() > 3 {
                let _ = std::fs::remove_file(backups.remove(0));
            }
        }
    }

    fn backup_count(&self) -> usize {
        std::fs::read_dir(self.activity_dir.join("backups"))
            .map_or(0, |entries| entries.filter_map(Result::ok).count())
    }

    /// Mirror one event into SQLite; failure is logged and
    /// counted, never loses the JSONL record and blocks it by
    /// at most [`DB_BUSY_TIMEOUT_MS`] under a locked DB
    /// (append-failure loss accepted-and-logged, per ledger).
    fn db_insert(&mut self, event: &Event) {
        // One transaction per record (history+detail+daily):
        // three autocommit writes measured ~10x the JSONL-only
        // record cost; batched it is one WAL commit.
        let day = day_key_of(&self.tz, event.timestamp);
        let bucket = self.days.get(&day).cloned();
        let Some(conn) = &mut self.db else { return };
        let result = (|| -> rusqlite::Result<()> {
            let tx = conn.transaction()?;
            insert_event_db(&tx, event)?;
            if let Some(bucket) = bucket {
                let data = daily_payload(&bucket);
                tx.execute(
                    "INSERT INTO usageDaily(dateKey,data) VALUES(?1,?2) \
                     ON CONFLICT(dateKey) DO UPDATE SET data=excluded.data",
                    rusqlite::params![day, data],
                )?;
            }
            tx.commit()
        })();
        if let Err(error) = result {
            self.db_write_failures += 1;
            tracing::warn!(%error, failures = self.db_write_failures, "activity db insert failed");
        }
    }

    /// Reconciliation snapshot: DB counts/sums vs the JSONL
    /// scan. `reconciled` only when counts and token sums match.
    #[must_use]
    pub fn db_report(&self) -> DbReport {
        let (events, corrupt) = self.scan_events();
        let jsonl_input: i64 = events.iter().map(|e| e.input_tokens).sum();
        let jsonl_output: i64 = events.iter().map(|e| e.output_tokens).sum();
        let mut report = DbReport {
            state: self.db_state.clone(),
            path: self.db_file(),
            sqlite_version: rusqlite::version().to_string(),
            jsonl_events: events.len(),
            corrupt_lines: corrupt,
            backups: self.backup_count(),
            write_failures: self.db_write_failures,
            size_bytes: std::fs::metadata(self.db_file()).map_or(0, |m| m.len()),
            ..DbReport::default()
        };
        if let Some(conn) = &self.db {
            let row = conn.query_row(
                "SELECT (SELECT COUNT(*) FROM usageHistory), \
                        (SELECT COUNT(*) FROM requestDetails), \
                        (SELECT COUNT(*) FROM usageDaily), \
                        COALESCE((SELECT SUM(promptTokens) FROM usageHistory),0), \
                        COALESCE((SELECT SUM(completionTokens) FROM usageHistory),0), \
                        (SELECT freelist_count FROM pragma_freelist_count()), \
                        (SELECT page_size FROM pragma_page_size())",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                    ))
                },
            );
            if let Ok((history, details, daily, input, output, freelist, page)) = row {
                report.history_rows = history;
                report.detail_rows = details;
                report.daily_rows = daily;
                report.input_tokens = input;
                report.output_tokens = output;
                report.reclaimable_bytes =
                    u64::try_from(freelist.saturating_mul(page)).unwrap_or(0);
                report.reconciled = usize::try_from(history).unwrap_or(usize::MAX) == events.len()
                    && input == jsonl_input
                    && output == jsonl_output;
            }
        }
        report
    }

    /// Real `VACUUM` (Go `database_maintenance.go` parity);
    /// returns `(size_bytes, reclaimable_bytes)` after.
    pub fn vacuum_db(&mut self) -> (u64, u64) {
        if let Some(conn) = &self.db
            && let Err(error) = conn.execute_batch("VACUUM")
        {
            self.db_write_failures += 1;
            tracing::warn!(%error, "activity db vacuum failed");
        }
        let report = self.db_report();
        (report.size_bytes, report.reclaimable_bytes)
    }

    /// Rollup totals for `window` (`getUsage`).
    #[must_use]
    pub fn stats(&self, window: &str, now_ms: i64) -> UsageStats {
        let start = window_start(&self.tz, window, now_ms);
        let mut stats = UsageStats::default();
        let mut duration_ms: i64 = 0;
        for (day, bucket) in &self.days {
            match parse_day_start(&self.tz, day) {
                Some(day_start) => {
                    if day_start < start {
                        continue;
                    }
                }
                None => {
                    if start > 0 {
                        continue;
                    }
                }
            }
            stats.total_requests = stats.total_requests.wrapping_add(bucket.requests);
            stats.ok_requests = stats.ok_requests.wrapping_add(bucket.ok);
            stats.error_requests = stats.error_requests.wrapping_add(bucket.error);
            stats.total_input_tokens = stats.total_input_tokens.wrapping_add(bucket.input_tokens);
            stats.total_output_tokens =
                stats.total_output_tokens.wrapping_add(bucket.output_tokens);
            stats.total_cached_tokens =
                stats.total_cached_tokens.wrapping_add(bucket.cached_tokens);
            stats.total_cost += bucket.cost;
            stats.failover_count = stats.failover_count.wrapping_add(bucket.failover);
            duration_ms = duration_ms.wrapping_add(bucket.duration_ms);
            for (model, activity) in &bucket.per_model {
                let target = stats.per_model.entry(model.clone()).or_default();
                target.requests = target.requests.wrapping_add(activity.requests);
                target.ok = target.ok.wrapping_add(activity.ok);
                target.input_tokens = target.input_tokens.wrapping_add(activity.input_tokens);
                target.output_tokens = target.output_tokens.wrapping_add(activity.output_tokens);
                target.cached_tokens = target.cached_tokens.wrapping_add(activity.cached_tokens);
                target.cost += activity.cost;
            }
            for (upstream, activity) in &bucket.per_upstream {
                let target = stats.per_upstream.entry(upstream.clone()).or_default();
                target.requests = target.requests.wrapping_add(activity.requests);
                target.ok = target.ok.wrapping_add(activity.ok);
                target.cost += activity.cost;
            }
        }
        if stats.total_requests > 0 {
            #[allow(clippy::cast_precision_loss)] // Go float64 division
            let avg = (duration_ms as f64 / stats.total_requests as f64).round();
            #[allow(clippy::cast_possible_truncation)] // Go int64(float64)
            {
                stats.avg_duration_ms = avg as i64;
            }
        }
        stats
    }
}

/// RFC3339 UTC with millisecond precision (Go detail-row
/// timestamp shape; history rows here use the same, stated
/// divergence from Go's second-precision history stamps).
fn rfc3339_ms(ts_ms: i64) -> String {
    let days = ts_ms.div_euclid(86_400_000);
    let rem = ts_ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3_600_000,
        (rem / 60_000) % 60,
        (rem / 1000) % 60,
        rem % 1000
    )
}

fn chmod_db_files(file: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let path = PathBuf::from(format!("{}{suffix}", file.display()));
            if path.exists() {
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = file;
}

/// Open the A1 store with Go pragmas (`internal/db/client.go`:
/// WAL, synchronous NORMAL, cache -8000, `foreign_keys` ON;
/// single connection under the store mutex, so no pool).
/// `busy_timeout` starts at Go's 5000 for DDL/backfill, then
/// `init_db` drops it to [`DB_BUSY_TIMEOUT_MS`] for the
/// record path. Schema is additive-only, Go-named tables with
/// DDL-compatible columns; no settings/connections tables, so
/// this is not a full Go database — stated precisely.
fn open_activity_db(file: &Path) -> rusqlite::Result<rusqlite::Connection> {
    let conn = rusqlite::Connection::open(file)?;
    conn.execute_batch(&format!(
        "PRAGMA journal_mode=WAL; \
         PRAGMA busy_timeout={DB_INIT_BUSY_TIMEOUT_MS}; \
         PRAGMA synchronous=NORMAL; \
         PRAGMA temp_store=MEMORY; \
         PRAGMA cache_size=-8000; \
         PRAGMA foreign_keys=ON; \
         CREATE TABLE IF NOT EXISTS usageHistory (\
           id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL, \
           provider TEXT, model TEXT, connectionId TEXT, apiKey TEXT, \
           endpoint TEXT, promptTokens INTEGER DEFAULT 0, \
           completionTokens INTEGER DEFAULT 0, cost REAL DEFAULT 0, \
           status TEXT, tokens TEXT, meta TEXT, \
           clientKey TEXT DEFAULT '', sessionTag TEXT DEFAULT '', \
           tags TEXT DEFAULT ''); \
         CREATE INDEX IF NOT EXISTS idx_uh_ts ON usageHistory(timestamp DESC); \
         CREATE INDEX IF NOT EXISTS idx_uh_model ON usageHistory(model); \
         CREATE INDEX IF NOT EXISTS idx_uh_analytics \
           ON usageHistory(timestamp,provider,model,status,promptTokens,completionTokens,cost); \
         CREATE TABLE IF NOT EXISTS usageDaily (\
           dateKey TEXT PRIMARY KEY, data TEXT NOT NULL); \
         CREATE TABLE IF NOT EXISTS requestDetails (\
           id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, provider TEXT, \
           model TEXT, connectionId TEXT, status TEXT, data TEXT NOT NULL); \
         CREATE INDEX IF NOT EXISTS idx_rd_ts ON requestDetails(timestamp DESC); \
         CREATE INDEX IF NOT EXISTS idx_rd_provider ON requestDetails(provider); \
         CREATE INDEX IF NOT EXISTS idx_rd_model ON requestDetails(model);"
    ))?;
    Ok(conn)
}

/// `usageDaily.data` payload: the day bucket plus the `_v`
/// shape marker (see [`PAYLOAD_VERSION`]).
fn daily_payload(bucket: &DayBucket) -> String {
    let mut value = serde_json::to_value(bucket).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(object) = value.as_object_mut() {
        object.insert("_v".to_string(), PAYLOAD_VERSION.into());
    }
    value.to_string()
}

/// One event into history+detail. Credential columns stay
/// empty; `tokens`/`meta` carry only counters and routing
/// labels already in the JSONL event — no bodies, no keys.
fn insert_event_db(conn: &rusqlite::Connection, event: &Event) -> rusqlite::Result<()> {
    let tokens = serde_json::json!({
        "_v": PAYLOAD_VERSION,
        "cachedTokens": event.cached_tokens,
        "cacheCreationTokens": event.cache_creation_tokens,
        "cacheCreation1hTokens": event.cache_creation_1h_tokens,
        "reasoningTokens": event.reasoning_tokens,
    })
    .to_string();
    let meta = serde_json::json!({
        "_v": PAYLOAD_VERSION,
        "kind": event.kind,
        "requestedModel": event.requested_model,
        "durationMs": event.duration_ms,
        "statusCode": event.status_code,
        "finishReason": event.finish_reason,
        "toolCalls": event.tool_calls,
        "failoverFrom": event.failover_from,
        "client": event.client,
        "apiKeyId": event.api_key_id,
        "apiKeyName": event.api_key_name,
    })
    .to_string();
    let stamp = rfc3339_ms(event.timestamp);
    conn.execute(
        "INSERT OR IGNORE INTO usageHistory(id,timestamp,provider,model,connectionId,\
         apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta,\
         clientKey,sessionTag,tags) \
         VALUES(?1,?2,?3,?4,'','',?5,?6,?7,?8,?9,?10,?11,?12,'','')",
        rusqlite::params![
            event.id,
            stamp,
            event.upstream,
            event.model,
            event.kind,
            event.input_tokens,
            event.output_tokens,
            event.cost,
            event.status,
            tokens,
            meta,
            event.api_key_display,
        ],
    )?;
    let data = go_marshal(event).unwrap_or_else(|| "{}".to_string());
    conn.execute(
        "INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) \
         VALUES(?1,?2,?3,?4,'',?5,?6) ON CONFLICT(id) DO NOTHING",
        rusqlite::params![
            event.id.to_string(),
            stamp,
            event.upstream,
            event.model,
            event.status,
            data,
        ],
    )?;
    Ok(())
}

/// Idempotent backfill in one transaction: existing rows are
/// kept (`INSERT OR IGNORE` / detail `DO NOTHING`, Go detail
/// conflict semantics), so a crash mid-backfill rolls back and
/// the next open resumes to the same state.
fn backfill_db(
    conn: &mut rusqlite::Connection,
    events: &[Event],
    days: &BTreeMap<String, DayBucket>,
) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    for event in events {
        insert_event_db(&tx, event)?;
    }
    for (day, bucket) in days {
        let data = daily_payload(bucket);
        tx.execute(
            "INSERT INTO usageDaily(dateKey,data) VALUES(?1,?2) \
             ON CONFLICT(dateKey) DO UPDATE SET data=excluded.data",
            rusqlite::params![day, data],
        )?;
    }
    tx.commit()
}

/// Doctor line for the A1 store: read-only, no migration side
/// effect. Absent/corrupt/disabled states are explicit, never
/// a silent empty store.
#[must_use]
pub fn doctor_line(data_dir: &Path) -> String {
    if std::env::var_os("ROUTER_ACTIVITY_DB").is_some_and(|v| v == "off") {
        return "activity db: disabled (ROUTER_ACTIVITY_DB=off), JSONL authoritative".to_string();
    }
    let activity_dir = data_dir.join("activity");
    let file = activity_dir.join("activity.sqlite3");
    if !file.exists() {
        return format!(
            "activity db: absent at {} (created on first serve, JSONL authoritative)",
            file.display()
        );
    }
    let opened =
        rusqlite::Connection::open_with_flags(&file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY);
    let conn = match opened {
        Ok(conn) => conn,
        Err(error) => {
            return format!(
                "activity db: ERROR opening {}: {error} (JSONL authoritative)",
                file.display()
            );
        }
    };
    let counts = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM usageHistory), \
                COALESCE((SELECT SUM(promptTokens) FROM usageHistory),0), \
                COALESCE((SELECT SUM(completionTokens) FROM usageHistory),0)",
        [],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        },
    );
    let (rows, input, output) = match counts {
        Ok(values) => values,
        Err(error) => {
            return format!(
                "activity db: ERROR reading {}: {error} (JSONL authoritative)",
                file.display()
            );
        }
    };
    // Reconcile against the JSONL scan without opening the store.
    let probe = ActivityStore {
        dir: data_dir.to_path_buf(),
        activity_dir: activity_dir.clone(),
        recent: Vec::new(),
        days: BTreeMap::new(),
        dirty_months: BTreeSet::new(),
        in_flight: HashMap::new(),
        in_flight_seq: Vec::new(),
        next_id: 1,
        next_flight_id: 1,
        tz: Tz::local(),
        corrupt_lines: std::cell::Cell::new(0),
        db: None,
        db_state: String::new(),
        db_write_failures: 0,
    };
    let (events, corrupt) = probe.scan_events();
    let jsonl_input: i64 = events.iter().map(|e| e.input_tokens).sum();
    let jsonl_output: i64 = events.iter().map(|e| e.output_tokens).sum();
    let reconciled = usize::try_from(rows).unwrap_or(usize::MAX) == events.len()
        && input == jsonl_input
        && output == jsonl_output;
    format!(
        "activity db: sqlite {} {} rows {rows} jsonl {} corrupt {corrupt} backups {} {}",
        rusqlite::version(),
        file.display(),
        events.len(),
        probe.backup_count(),
        if reconciled {
            "reconciled"
        } else {
            "NOT reconciled (JSONL authoritative)"
        }
    )
}

/// One persisted event line, with the original's validation:
/// timestamp number, model/upstream strings, status ok|error,
/// and typed fields (a quoted number rejects the line).
fn parse_event_line(line: &str) -> Option<Event> {
    if line.is_empty() {
        return None;
    }
    let raw: Value = serde_json::from_str(line).ok()?;
    let object = raw.as_object()?;
    if !object.get("timestamp")?.is_number()
        || !object.get("model")?.is_string()
        || !object.get("upstream")?.is_string()
    {
        return None;
    }
    let event: Event = serde_json::from_value(raw).ok()?;
    if event.status != "ok" && event.status != "error" {
        return None;
    }
    Some(event)
}

/// Go `json.Marshal`: compact, HTML-escaping `<`, `>`, `&`.
fn go_marshal<T: Serialize>(value: &T) -> Option<String> {
    let text = serde_json::to_string(value).ok()?;
    Some(html_escape(&text))
}

fn html_escape(text: &str) -> String {
    text.replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
}

/// Indented JSON, temp + rename, mode 0600 (`writeJsonAtomic`).
fn write_json_atomic<T: Serialize>(file: &Path, data: &T) -> std::io::Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(data)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    // Go appends ".<pid>.tmp" to the full name, keeping ".json".
    let tmp = PathBuf::from(format!("{}.{}.tmp", file.display(), std::process::id()));
    std::fs::write(&tmp, format!("{}\n", html_escape(&body)))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("activity-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn event(id: i64, timestamp: i64, status: &str) -> Event {
        Event {
            id,
            timestamp,
            kind: "chat".to_string(),
            model: "big-pickle".to_string(),
            requested_model: "big-pickle".to_string(),
            upstream: "zen".to_string(),
            input_tokens: 10,
            output_tokens: 5,
            cached_tokens: Some(2),
            duration_ms: 100,
            status: status.to_string(),
            ..Event::default()
        }
    }

    #[test]
    fn civil_round_trip_and_windows() {
        for (y, m, d) in [(1970, 1, 1), (2026, 12, 22), (2000, 2, 29), (1900, 3, 1)] {
            assert_eq!(civil_from_days(days_from_civil(y, m, d)), (y, m, d));
        }
        let tz = Tz::fixed(7 * 3600);
        // 2026-12-22T03:00Z is 10:00 in WIB; today starts 17:00Z prior.
        let now = days_from_civil(2026, 12, 22) * 86_400_000 + 3 * 3_600_000;
        assert_eq!(day_key_of(&tz, now), "2026-12-22");
        assert_eq!(
            window_start(&tz, "today", now),
            days_from_civil(2026, 12, 21) * 86_400_000 + 17 * 3_600_000
        );
        assert_eq!(window_start(&tz, "all", now), 0);
        assert_eq!(
            window_start(&tz, "bogus", now),
            window_start(&tz, "60d", now)
        );
    }

    #[test]
    fn record_stats_events_and_reopen() {
        let dir = temp_dir("record");
        let tz = Tz::fixed(0);
        let now = days_from_civil(2026, 12, 22) * 86_400_000 + 3_600_000;
        {
            let mut store = ActivityStore::open_with_tz(&dir, tz.clone());
            store.record(
                Input {
                    kind: "chat".to_string(),
                    model: "big-pickle".to_string(),
                    requested_model: "combo/fast".to_string(),
                    upstream: "zen".to_string(),
                    input_tokens: 10,
                    output_tokens: 5,
                    cached_tokens: Some(0),
                    duration_ms: 120,
                    status: "ok".to_string(),
                    failover_from: "combo/fast".to_string(),
                    client: "curl".to_string(),
                    ..Input::default()
                },
                now,
            );
            store.record(
                Input {
                    kind: "chat".to_string(),
                    model: "kilo-auto/free".to_string(),
                    requested_model: "kilo-auto/free".to_string(),
                    upstream: "kilo".to_string(),
                    duration_ms: 80,
                    status: "error".to_string(),
                    status_code: Some(429),
                    ..Input::default()
                },
                now + 1000,
            );
            let stats = store.stats("all", now + 2000);
            assert_eq!(stats.total_requests, 2);
            assert_eq!(stats.ok_requests, 1);
            assert_eq!(stats.error_requests, 1);
            assert_eq!(stats.failover_count, 1);
            assert_eq!(stats.avg_duration_ms, 100);
            assert_eq!(stats.per_model["big-pickle"].input_tokens, 10);
            let events = store.get_events(10, "all", now + 2000);
            assert_eq!(events.len(), 2);
            assert_eq!(events[0].upstream, "kilo");
            assert_eq!(events[1].cached_tokens, Some(0));
        }
        // Reopen: rollups + recent survive.
        let store = ActivityStore::open_with_tz(&dir, tz);
        assert_eq!(store.stats("all", now).total_requests, 2);
        assert_eq!(store.get_events(10, "all", now).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_dedupes_and_clears_cached_zero() {
        let dir = temp_dir("import");
        let mut store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
        let now = days_from_civil(2026, 12, 22) * 86_400_000;
        let mut first = event(1, now, "ok");
        first.cached_tokens = Some(0);
        assert_eq!(store.import_events(vec![first.clone()], false), 1);
        assert_eq!(store.import_events(vec![first], false), 0);
        let events = store.get_events(10, "all", now);
        assert_eq!(events[0].cached_tokens, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn in_flight_prunes_after_ttl() {
        let dir = temp_dir("flight");
        let mut store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
        let id = store.start_request(InFlight {
            timestamp: 1000,
            client: "curl".to_string(),
            model: "m".to_string(),
            requested_model: "m".to_string(),
            upstream: "zen".to_string(),
            ..InFlight::default()
        });
        assert_eq!(id, 1);
        assert_eq!(store.get_in_flight(1000 + 120_000).len(), 1);
        assert_eq!(store.get_in_flight(1000 + 120_001).len(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a1_backfill_reconciles_and_is_idempotent() {
        let dir = temp_dir("a1-backfill");
        let activity = dir.join("activity");
        std::fs::create_dir_all(&activity).unwrap();
        let now = days_from_civil(2026, 12, 22) * 86_400_000 + 3_600_000;
        let line = |id: i64| go_marshal(&event(id, now + id * 1000, "ok")).unwrap();
        std::fs::write(
            activity.join("events-2026-12.jsonl"),
            format!("{}\nnot json\n{}\n", line(1), line(2)),
        )
        .unwrap();
        {
            let store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
            let report = store.db_report();
            assert_eq!(report.state, "dual-write");
            assert_eq!(report.history_rows, 2);
            assert_eq!(report.detail_rows, 2);
            assert_eq!(report.jsonl_events, 2);
            assert_eq!(report.corrupt_lines, 1);
            assert!(report.reconciled, "{report:?}");
            assert_eq!(report.backups, 1);
            assert_ne!(report.sqlite_version, "");
            // JSONL untouched by migration.
            let text = std::fs::read_to_string(activity.join("events-2026-12.jsonl")).unwrap();
            assert!(text.contains("not json"));
        }
        // Reopen: backfill resumes idempotently, no dup rows,
        // no second backup set.
        let store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
        let report = store.db_report();
        assert_eq!(report.history_rows, 2);
        assert!(report.reconciled);
        assert_eq!(report.backups, 1);
        let doctor = doctor_line(&dir);
        assert!(doctor.contains("reconciled"), "{doctor}");
        assert!(doctor.contains("corrupt 1"), "{doctor}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a1_record_prune_vacuum_dual_write() {
        let dir = temp_dir("a1-record");
        let now = days_from_civil(2026, 12, 22) * 86_400_000 + 3_600_000;
        let mut store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
        for offset in [0, 1000] {
            store.record(
                Input {
                    kind: "chat".to_string(),
                    model: "big-pickle".to_string(),
                    requested_model: "big-pickle".to_string(),
                    upstream: "zen".to_string(),
                    input_tokens: 10,
                    output_tokens: 5,
                    status: "ok".to_string(),
                    ..Input::default()
                },
                now + offset,
            );
        }
        let report = store.db_report();
        assert_eq!(report.history_rows, 2);
        assert_eq!(report.daily_rows, 1);
        assert!(report.reconciled, "{report:?}");
        let (pruned, carried) = store.prune_before(now + 500, false);
        assert_eq!((pruned, carried), (1, 15));
        let report = store.db_report();
        assert_eq!(report.history_rows, 1);
        assert!(report.reconciled, "{report:?}");
        let (size, reclaimable) = store.vacuum_db();
        assert!(size > 0);
        assert_eq!(reclaimable, 0);
        // Clear empties both stores, dual-write continues.
        store.clear().unwrap();
        assert_eq!(store.db_report().history_rows, 0);
        store.record(
            Input {
                kind: "chat".to_string(),
                model: "m".to_string(),
                upstream: "zen".to_string(),
                status: "ok".to_string(),
                ..Input::default()
            },
            now + 2000,
        );
        assert_eq!(store.db_report().history_rows, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a1_locked_db_bounds_record_stall_and_counts_failure() {
        let dir = temp_dir("a1-locked");
        let now = days_from_civil(2026, 12, 22) * 86_400_000 + 3_600_000;
        let mut store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
        // A second connection holds an exclusive write lock, as
        // a stuck external writer would.
        let locker = rusqlite::Connection::open(store.db_file()).unwrap();
        locker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let started = std::time::Instant::now();
        store.record(
            Input {
                kind: "chat".to_string(),
                model: "big-pickle".to_string(),
                upstream: "zen".to_string(),
                input_tokens: 10,
                output_tokens: 5,
                status: "ok".to_string(),
                ..Input::default()
            },
            now,
        );
        let elapsed = started.elapsed();
        // Bounded by DB_BUSY_TIMEOUT_MS, nowhere near Go's 5s:
        // the JSONL record stands, the DB insert is the loss.
        assert!(
            elapsed < std::time::Duration::from_millis(1500),
            "record stalled {elapsed:?} behind locked DB"
        );
        assert_eq!(store.get_all_events().len(), 1);
        let report = store.db_report();
        assert_eq!(report.jsonl_events, 1);
        assert_eq!(report.history_rows, 0);
        assert_eq!(report.write_failures, 1);
        locker.execute_batch("ROLLBACK").unwrap();
        drop(locker);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a1_payload_version_and_local_datekey() {
        // 2026-12-22T17:30:00.123Z is 2026-12-23 00:30 WIB:
        // local dateKey (JS parity) buckets it on the 23rd
        // where Go's UTC dateKey would use the 22nd, and the
        // history stamp keeps millis (JS/detail shape) where
        // Go history stamps are second-precision.
        let dir = temp_dir("a1-tz");
        let now = days_from_civil(2026, 12, 22) * 86_400_000 + 17 * 3_600_000 + 1_800_123;
        let mut store = ActivityStore::open_with_tz(&dir, Tz::fixed(7 * 3600));
        store.record(
            Input {
                kind: "chat".to_string(),
                model: "big-pickle".to_string(),
                upstream: "zen".to_string(),
                input_tokens: 10,
                output_tokens: 5,
                status: "ok".to_string(),
                ..Input::default()
            },
            now,
        );
        let conn = rusqlite::Connection::open(store.db_file()).unwrap();
        let (stamp, tokens, meta): (String, String, String) = conn
            .query_row(
                "SELECT timestamp,tokens,meta FROM usageHistory",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(stamp, "2026-12-22T17:30:00.123Z");
        for payload in [tokens, meta] {
            let value: Value = serde_json::from_str(&payload).unwrap();
            assert_eq!(value["_v"], PAYLOAD_VERSION, "{payload}");
        }
        let (day, data): (String, String) = conn
            .query_row("SELECT dateKey,data FROM usageDaily", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(day, "2026-12-23");
        let daily: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(daily["_v"], PAYLOAD_VERSION);
        assert_eq!(daily["requests"], 1);
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a1_doctor_absent_is_explicit() {
        let dir = temp_dir("a1-absent");
        let line = doctor_line(&dir);
        assert!(line.contains("absent"), "{line}");
        assert!(line.contains("JSONL authoritative"), "{line}");
    }

    #[test]
    fn posix_tz_parsing() {
        assert_eq!(parse_posix_tz("WIB-7"), Some(Tz::Fixed(7 * 3600)));
        assert_eq!(parse_posix_tz("EST5"), Some(Tz::Fixed(-5 * 3600)));
        assert_eq!(parse_posix_tz("CST-8:30"), Some(Tz::Fixed(8 * 3600 + 1800)));
        assert_eq!(parse_posix_tz("UTC"), None);
    }
}
