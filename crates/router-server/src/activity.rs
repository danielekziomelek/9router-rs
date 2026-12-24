//! Usage/activity store. Reads are Go-shaped
//! (9router-go `internal/handlers` usage views over these events).
//! A1 read-switch: SQLite `usageHistory` is the primary read
//! source; the JSONL month files remain the dual-write
//! fallback/rollback store (`ROUTER_ACTIVITY_DB=off`, corrupt
//! DB, or a failed DB read all serve JSONL, counted+logged).
//!
//! Persistence under `<data_dir>/activity`: append-only month
//! files `events-YYYY-MM.jsonl` (one JSON event per line, mode
//! 0600), per-month day rollups `usage-YYYY-MM.json`, and (A1)
//! `activity.sqlite3`, a rusqlite/bundled-SQLite dual-write store
//! with Go-named tables (`usageHistory`/`usageDaily`/
//! `requestDetails`, DDL-compatible columns; `tokens`/`meta`/
//! daily payloads are 9router-rs shapes and credential columns
//! stay empty — no verbatim content or keys are stored). JSONL
//! is untouched by migration; rollback is deleting/renaming
//! the DB or `ROUTER_ACTIVITY_DB=off` (JSONL then serves every
//! read, and the next DB open backfills what it missed).
//! Retention (Go `usage_retention.go` bounds): `requestDetails`
//! diagnostic rows are pruned past 30 days / newest 5000 on
//! open and at most every 6h on the record path — history
//! reads reconstruct from `usageHistory`, so detail pruning
//! loses no usage history. `usageHistory` + JSONL are the
//! ledger: kept until the operator prune endpoints run, which
//! bound both stores together (Go ledger opt-in parity).
//! JSONL backups keep the 3 newest per month file. A legacy `<data_dir>/activity.json`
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
use std::io::Write as _;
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
/// Go `DefaultRequestDetailRetention` (30d) and
/// `retentionMaxRows` (5000) for the diagnostic detail table.
const DETAIL_RETENTION_MS: i64 = 30 * 86_400_000;
const DETAIL_MAX_ROWS: i64 = 5000;
/// Go retention loop interval (6h); the pass also runs on
/// open instead of Go's 60s initial delay (stated divergence:
/// no timer thread, record path checks the clock).
const RETENTION_INTERVAL_MS: i64 = 6 * 3_600_000;

#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if shape
fn f64_is_zero(value: &f64) -> bool {
    *value == 0.0
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if shape
fn i64_is_zero(value: &i64) -> bool {
    *value == 0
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
    /// RTK tokens saved on this request (whole-body len/4
    /// estimator, Go `applyTokenSavers`); 0/absent when RTK
    /// was off, bypassed, or compressed nothing. RTK only:
    /// caveman input compression is unmeasured in Go too.
    #[serde(default, skip_serializing_if = "i64_is_zero")]
    pub tokens_saved: i64,
    /// Whole-body original-token estimate the savings were
    /// measured against (Go `OriginalInputTokens`).
    #[serde(default, skip_serializing_if = "i64_is_zero")]
    pub rtk_original_tokens: i64,
    /// Per-filter RTK counts (Go `rtkCategoryCounts`);
    /// counts only, never sample/content.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rtk_category_counts: crate::rtk::CategoryCounts,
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
    pub tokens_saved: i64,
    pub rtk_original_tokens: i64,
    pub rtk_category_counts: crate::rtk::CategoryCounts,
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
    #[serde(skip_serializing_if = "i64_is_zero")]
    pub total_tokens_saved: i64,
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
    #[serde(default, skip_serializing_if = "i64_is_zero")]
    tokens_saved: i64,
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
    /// DB reads that fell back to JSONL since open (corrupt
    /// row/shape or query error); never silent.
    read_fallbacks: std::cell::Cell<usize>,
    /// A dual-write failed since open, so the DB may lag
    /// JSONL: reads union both stores until the next open
    /// backfills and reconciles.
    db_lagging: std::cell::Cell<bool>,
    last_retention_ms: i64,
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
    /// `sqlite` | `jsonl` | `sqlite+jsonl (db lagging)`.
    pub read_source: String,
    pub read_fallbacks: usize,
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
            read_fallbacks: std::cell::Cell::new(0),
            db_lagging: std::cell::Cell::new(false),
            last_retention_ms: 0,
        };
        let _ = std::fs::create_dir_all(&store.dir);
        store.load_rollups();
        store.migrate_legacy_file();
        store.init_db();
        store.load_recent();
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
        if let Some(events) = raw.events
            && self.import_events(events, false).is_err()
        {
            // Import aborted (e.g. JSONL append failure): keep
            // the legacy file in place for the next open.
            return;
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
        Self::rollup_add(&mut self.days, &self.tz, event);
        self.dirty_months
            .insert(month_key_of(&self.tz, event.timestamp));
    }

    fn rollup_add(days: &mut BTreeMap<String, DayBucket>, tz: &Tz, event: &Event) {
        let day = day_key_of(tz, event.timestamp);
        let bucket = days.entry(day).or_default();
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
        bucket.tokens_saved = bucket.tokens_saved.wrapping_add(event.tokens_saved);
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
            tokens_saved: input.tokens_saved,
            rtk_original_tokens: input.rtk_original_tokens,
            rtk_category_counts: input.rtk_category_counts,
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
        if now_ms.saturating_sub(self.last_retention_ms) >= RETENTION_INTERVAL_MS {
            self.retention_pass(now_ms);
        }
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
        if self.db.is_some() {
            // SQLite-primary: newest-first window over the
            // primary read (unioned with JSONL while lagging).
            let mut out: Vec<Event> = self
                .get_all_events()
                .into_iter()
                .filter(|event| event.timestamp >= start)
                .collect();
            out.reverse();
            out.truncate(limit);
            return out;
        }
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
        if let Some(conn) = &self.db {
            match read_db_events(conn) {
                Ok(mut events) => {
                    if self.db_lagging.get() {
                        // A dual-write failed since open: union
                        // JSONL so the missed event still reads;
                        // next open backfills it into SQLite.
                        let (jsonl, corrupt) = self.scan_events();
                        self.corrupt_lines.set(corrupt);
                        let seen: BTreeSet<i64> = events.iter().map(|e| e.id).collect();
                        events.extend(jsonl.into_iter().filter(|e| !seen.contains(&e.id)));
                        events.sort_by_key(|event| event.id);
                    }
                    return events;
                }
                Err(error) => {
                    self.read_fallbacks.set(self.read_fallbacks.get() + 1);
                    tracing::warn!(%error, fallbacks = self.read_fallbacks.get(), "activity db read failed; JSONL fallback");
                }
            }
        }
        let (all, corrupt) = self.scan_events();
        self.corrupt_lines.set(corrupt);
        all
    }

    /// Which store serves reads right now (doctor/report).
    #[must_use]
    pub fn read_source(&self) -> &'static str {
        if self.db.is_none() {
            "jsonl"
        } else if self.db_lagging.get() {
            "sqlite+jsonl (db lagging)"
        } else {
            "sqlite"
        }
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
    /// Order (A1 blocker fix): the SQLite delete runs FIRST in
    /// one transaction (`usageHistory` + `requestDetails` +
    /// `usageDaily`); on failure (e.g. locked DB) this aborts
    /// before touching memory or JSONL, so counts/JSONL stay
    /// intact and a retry after unlock succeeds. Only after
    /// the DB commit are JSONL/rollups removed; a removal
    /// failure then reports `Err` honestly (JSONL ahead, next
    /// open backfills — never a silent success).
    ///
    /// # Errors
    /// The DB delete error, or the JSONL remove error.
    pub fn clear(&mut self) -> std::io::Result<()> {
        if let Some(conn) = &mut self.db {
            let deleted = (|| -> rusqlite::Result<()> {
                let tx = conn.transaction()?;
                tx.execute("DELETE FROM usageHistory", [])?;
                tx.execute("DELETE FROM requestDetails", [])?;
                tx.execute("DELETE FROM usageDaily", [])?;
                tx.commit()
            })();
            if let Err(error) = deleted {
                self.db_write_failures += 1;
                tracing::warn!(%error, "activity db clear failed; JSONL untouched");
                return Err(std::io::Error::other(format!(
                    "activity db clear failed: {error}"
                )));
            }
        }
        self.recent.clear();
        self.days.clear();
        self.dirty_months.clear();
        self.next_id = 1;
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
    ///
    /// Order/atomicity (A1 audit): `replace` goes through
    /// [`Self::clear`], so a locked DB aborts the import
    /// before any JSONL/memory change (counts unchanged,
    /// retry after unlock succeeds). Accepted events append
    /// to JSONL first (append failure aborts before DB/memory
    /// apply; partial appends dedupe by id on retry), then
    /// rollups/recent apply and each event mirrors to SQLite
    /// (a mirror failure marks the DB lagging and backfills
    /// on next open — JSONL is the record, never lost).
    ///
    /// # Errors
    /// The clear error on `replace`, or a JSONL append error.
    pub fn import_events(&mut self, incoming: Vec<Event>, replace: bool) -> Result<i64, String> {
        let valid: Vec<Event> = incoming
            .into_iter()
            .filter(|event| event.status == "ok" || event.status == "error")
            .collect();
        if replace {
            self.clear().map_err(|error| error.to_string())?;
        }
        let mut seen: BTreeSet<i64> = self.get_all_events().into_iter().map(|e| e.id).collect();
        let mut next_id = self.next_id;
        let mut by_month: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut accepted: Vec<Event> = Vec::new();
        for event in valid {
            let mut id = event.id;
            if id == 0 {
                id = next_id;
                next_id += 1;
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
            if materialized.id >= next_id {
                next_id = materialized.id + 1;
            }
            accepted.push(materialized);
        }
        // JSONL append before any memory/DB apply.
        for (month, lines) in &by_month {
            std::fs::create_dir_all(&self.activity_dir)
                .map_err(|error| format!("activity import mkdir failed: {error}"))?;
            let mut options = std::fs::OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let mut handle = options
                .open(self.events_file(month))
                .map_err(|error| format!("activity import append failed: {error}"))?;
            for line in lines {
                writeln!(handle, "{line}")
                    .map_err(|error| format!("activity import append failed: {error}"))?;
            }
        }
        self.next_id = next_id;
        for event in &accepted {
            self.add_to_rollup(event);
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
        Ok(count)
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

    /// Stage kept month files as `<file>.prune-tmp` beside
    /// their targets (non-destructive; renamed over only
    /// after the DB prune commits).
    fn stage_prune_files(
        &self,
        by_month: &BTreeMap<String, Vec<String>>,
    ) -> Result<Vec<(PathBuf, PathBuf)>, String> {
        std::fs::create_dir_all(&self.activity_dir)
            .map_err(|error| format!("activity prune staging failed: {error}"))?;
        let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (month, lines) in by_month {
            let target = self.events_file(month);
            let tmp = PathBuf::from(format!("{}.prune-tmp", target.display()));
            let mut options = std::fs::OpenOptions::new();
            options.create(true).write(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let write = (|| -> Result<(), String> {
                let mut handle = options
                    .open(&tmp)
                    .map_err(|error| format!("activity prune staging failed: {error}"))?;
                for line in lines {
                    writeln!(handle, "{line}")
                        .map_err(|error| format!("activity prune staging failed: {error}"))?;
                }
                Ok(())
            })();
            if let Err(error) = write {
                let _ = std::fs::remove_file(&tmp);
                for (done, _) in &staged {
                    let _ = std::fs::remove_file(done);
                }
                return Err(error);
            }
            staged.push((tmp, target));
        }
        Ok(staged)
    }

    /// SQLite prune delete in ONE transaction:
    /// `usageHistory` + `requestDetails` before the cutoff,
    /// `usageDaily` rebuilt from the kept set (a plain
    /// dateKey < cutoff-day delete left the cutoff day's row
    /// behind when no event that day was kept).
    fn db_prune_tx(
        &mut self,
        cutoff_ms: i64,
        kept_days: &BTreeMap<String, DayBucket>,
    ) -> Result<(), String> {
        let Some(conn) = &mut self.db else {
            return Ok(());
        };
        let cutoff_text = rfc3339_ms(cutoff_ms);
        let deleted = (|| -> rusqlite::Result<()> {
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM usageHistory WHERE timestamp < ?1",
                rusqlite::params![cutoff_text],
            )?;
            tx.execute(
                "DELETE FROM requestDetails WHERE timestamp < ?1",
                rusqlite::params![cutoff_text],
            )?;
            tx.execute("DELETE FROM usageDaily", [])?;
            for (day, bucket) in kept_days {
                let data = daily_payload(bucket);
                tx.execute(
                    "INSERT INTO usageDaily(dateKey,data) VALUES(?1,?2) \
                     ON CONFLICT(dateKey) DO UPDATE SET data=excluded.data",
                    rusqlite::params![day, data],
                )?;
            }
            tx.commit()
        })();
        if let Err(error) = deleted {
            self.db_write_failures += 1;
            tracing::warn!(%error, "activity db prune failed; JSONL untouched");
            return Err(format!("activity db prune failed: {error}"));
        }
        Ok(())
    }

    /// Prune events older than `cutoff_ms` (database
    /// prune/prune-usage): bounds BOTH stores, rebuilds
    /// rollups and the recent ring. `dry_run` only counts.
    /// Returns `(pruned, carried_tokens)` where carried is
    /// the pruned input+output token total.
    ///
    /// Order/atomicity (A1 blocker fix): kept month files are
    /// staged to temp files first (non-destructive), then the
    /// SQLite delete runs in ONE transaction
    /// (`usageHistory` + `requestDetails` + `usageDaily`,
    /// kept daily rows re-upserted in the same tx). A DB
    /// failure (e.g. locked) aborts before any JSONL/memory
    /// change — JSONL intact, counts unchanged, caller
    /// reports `success: false`, retry after unlock succeeds.
    /// Only after the DB commit are staged files renamed over
    /// the month files and obsolete files removed; a failure
    /// there also reports `Err` (JSONL ahead, next open
    /// backfills) rather than the old silent success that let
    /// pruned rows resurrect from a DB that was never pruned.
    ///
    /// # Errors
    /// Staging, DB delete, or JSONL rename/remove failure.
    pub fn prune_before(&mut self, cutoff_ms: i64, dry_run: bool) -> Result<(usize, i64), String> {
        let events = self.get_all_events();
        let (kept, pruned): (Vec<Event>, Vec<Event>) = events
            .into_iter()
            .partition(|event| event.timestamp >= cutoff_ms);
        let carried: i64 = pruned
            .iter()
            .map(|event| event.input_tokens.saturating_add(event.output_tokens))
            .sum();
        if dry_run || pruned.is_empty() {
            return Ok((pruned.len(), carried));
        }
        // Kept rollups + month lines, computed without
        // mutating memory (a DB abort leaves counts unchanged).
        let mut kept_days: BTreeMap<String, DayBucket> = BTreeMap::new();
        let mut by_month: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for event in &kept {
            Self::rollup_add(&mut kept_days, &self.tz, event);
            if let Some(line) = go_marshal(event) {
                by_month
                    .entry(month_key_of(&self.tz, event.timestamp))
                    .or_default()
                    .push(line);
            }
        }
        // Stage kept month files beside their targets, then
        // the SQLite delete FIRST in one transaction; either
        // failure leaves JSONL/memory untouched.
        let staged = self.stage_prune_files(&by_month)?;
        if let Err(error) = self.db_prune_tx(cutoff_ms, &kept_days) {
            for (tmp, _) in &staged {
                let _ = std::fs::remove_file(tmp);
            }
            return Err(error);
        }
        // DB committed: swap staged files in, drop obsolete
        // month/rollup files, then apply memory state.
        let mut result: Result<(), String> = Ok(());
        let kept_targets: BTreeSet<PathBuf> =
            staged.iter().map(|(_, target)| target.clone()).collect();
        for (tmp, target) in &staged {
            if let Err(error) = std::fs::rename(tmp, target) {
                result = Err(format!("activity prune JSONL swap failed: {error}"));
            }
        }
        for file in self.list_files("events-", ".jsonl") {
            if !kept_targets.contains(&file)
                && let Err(error) = std::fs::remove_file(&file)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                result = Err(format!("activity prune JSONL remove failed: {error}"));
            }
        }
        for file in self.list_files("usage-", ".json") {
            if let Err(error) = std::fs::remove_file(&file)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                result = Err(format!("activity prune rollup remove failed: {error}"));
            }
        }
        self.days = kept_days;
        self.dirty_months = by_month.keys().cloned().collect();
        self.recent = kept;
        if self.recent.len() > RECENT_CAP {
            self.recent = self.recent.split_off(self.recent.len() - RECENT_CAP);
        }
        self.save_rollups();
        result?;
        Ok((pruned.len(), carried))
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
                // Corrupt DB fails safe to JSONL before any
                // write touches it.
                let integrity: rusqlite::Result<String> =
                    conn.query_row("PRAGMA quick_check", [], |row| row.get(0));
                if !matches!(&integrity, Ok(text) if text == "ok") {
                    let detail = match integrity {
                        Ok(text) => text,
                        Err(error) => error.to_string(),
                    };
                    tracing::warn!(%detail, file = %file.display(), "activity db corrupt; JSONL fallback");
                    self.db_state = format!("error: corrupt db ({detail}); JSONL fallback");
                    chmod_db_files(&file);
                    return;
                }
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
                                self.db_state =
                                    "sqlite-primary (dual-write, JSONL fallback)".to_string();
                                // Rollups rebuild from the primary
                                // store so a lost/corrupt JSON
                                // rollup cannot skew stats; day
                                // keys stay local (no rebucket).
                                if let Some(conn) = &self.db
                                    && let Ok(events) = read_db_events(conn)
                                {
                                    self.days.clear();
                                    self.dirty_months.clear();
                                    for event in &events {
                                        self.add_to_rollup(event);
                                    }
                                    self.dirty_months.clear();
                                }
                                let now = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0));
                                self.retention_pass(now);
                            }
                            Err(error) => {
                                tracing::warn!(%error, "activity db busy_timeout failed; JSONL fallback");
                                self.db_state =
                                    format!("error: busy_timeout failed: {error}; JSONL fallback");
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "activity db backfill failed; JSONL fallback");
                        self.db_state = format!("error: backfill failed: {error}; JSONL fallback");
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, file = %file.display(), "activity db open failed; JSONL fallback");
                self.db_state = format!("error: {error}; JSONL fallback");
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
            self.db_lagging.set(true);
            tracing::warn!(%error, failures = self.db_write_failures, "activity db insert failed");
        }
    }

    /// Go detail-retention pass: drop `requestDetails` rows
    /// older than 30d, then oldest beyond newest 5000, in
    /// bounded chunks. Fail-open (counted+logged); history
    /// reads come from `usageHistory`, so nothing bills or
    /// reads from the pruned rows.
    fn retention_pass(&mut self, now_ms: i64) {
        self.last_retention_ms = now_ms;
        let Some(conn) = &self.db else { return };
        let cutoff = rfc3339_ms(now_ms.saturating_sub(DETAIL_RETENTION_MS));
        let result = (|| -> rusqlite::Result<usize> {
            let mut removed = 0_usize;
            loop {
                let n = conn.execute(
                    "DELETE FROM requestDetails WHERE id IN \
                     (SELECT id FROM requestDetails WHERE timestamp < ?1 LIMIT 5000)",
                    rusqlite::params![cutoff],
                )?;
                removed += n;
                if n < 5000 {
                    break;
                }
            }
            loop {
                let total: i64 =
                    conn.query_row("SELECT COUNT(*) FROM requestDetails", [], |r| r.get(0))?;
                let overflow = total - DETAIL_MAX_ROWS;
                if overflow <= 0 {
                    break;
                }
                let n = conn.execute(
                    "DELETE FROM requestDetails WHERE id IN \
                     (SELECT id FROM requestDetails ORDER BY timestamp ASC, \
                      CAST(id AS INTEGER) ASC LIMIT ?1)",
                    rusqlite::params![overflow.min(5000)],
                )?;
                removed += n;
                if n == 0 {
                    break;
                }
            }
            Ok(removed)
        })();
        match result {
            Ok(0) => {}
            Ok(removed) => {
                tracing::info!(removed, "activity detail retention pruned");
            }
            Err(error) => {
                self.db_write_failures += 1;
                tracing::warn!(%error, "activity detail retention failed (fail-open)");
            }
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
            read_source: self.read_source().to_string(),
            read_fallbacks: self.read_fallbacks.get(),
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
    /// returns `(size_bytes, reclaimable_bytes, ok)` after —
    /// a locked DB reports `ok: false`, never silent success.
    pub fn vacuum_db(&mut self) -> (u64, u64, bool) {
        let mut ok = true;
        if let Some(conn) = &self.db
            && let Err(error) = conn.execute_batch("VACUUM")
        {
            ok = false;
            self.db_write_failures += 1;
            tracing::warn!(%error, "activity db vacuum failed");
        }
        let report = self.db_report();
        (report.size_bytes, report.reclaimable_bytes, ok)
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
            stats.total_tokens_saved = stats.total_tokens_saved.wrapping_add(bucket.tokens_saved);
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
        "tokensSaved": event.tokens_saved,
        "rtkOriginalTokens": event.rtk_original_tokens,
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
        "rtkCategoryCounts": event.rtk_category_counts,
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

/// Parse our RFC3339-millis stamp back to epoch ms.
fn parse_rfc3339_ms(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    let num = |from: usize, len: usize| text.get(from..from + len)?.parse::<i64>().ok();
    let year = num(0, 4)?;
    let month = u32::try_from(num(5, 2)?).ok()?;
    let day = u32::try_from(num(8, 2)?).ok()?;
    let mut ms = days_from_civil(year, month, day) * 86_400_000
        + num(11, 2)? * 3_600_000
        + num(14, 2)? * 60_000
        + num(17, 2)? * 1000;
    if bytes.get(19) == Some(&b'.') {
        let frac: String = text[20..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if !frac.is_empty() {
            let scale = 10_i64.pow(u32::try_from(3usize.saturating_sub(frac.len())).unwrap_or(0));
            ms += frac.parse::<i64>().ok()? * scale;
        }
    }
    Some(ms)
}

/// Primary read: reconstruct every event from `usageHistory`
/// (columns + `tokens`/`meta` payloads carry the full event;
/// detail rows are diagnostics only and retention-pruned).
/// Any unparseable row errors the whole read so the caller
/// falls back to JSONL — never a silent partial history.
#[allow(clippy::too_many_lines)] // full event reconstruct
fn read_db_events(conn: &rusqlite::Connection) -> rusqlite::Result<Vec<Event>> {
    let mut stmt = conn.prepare(
        "SELECT id,timestamp,provider,model,endpoint,promptTokens,\
         completionTokens,cost,status,tokens,meta,clientKey \
         FROM usageHistory ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, i64>(6)?,
            row.get::<_, f64>(7)?,
            row.get::<_, Option<String>>(8)?,
            row.get::<_, Option<String>>(9)?,
            row.get::<_, Option<String>>(10)?,
            row.get::<_, Option<String>>(11)?,
        ))
    })?;
    let mut events = Vec::new();
    for row in rows {
        let (
            id,
            stamp,
            provider,
            model,
            endpoint,
            input,
            output,
            cost,
            status,
            tokens,
            meta,
            client_key,
        ) = row?;
        let invalid = || {
            rusqlite::Error::InvalidColumnType(
                0,
                "usageHistory row".to_string(),
                rusqlite::types::Type::Text,
            )
        };
        let timestamp = parse_rfc3339_ms(&stamp).ok_or_else(invalid)?;
        let tokens: Value = tokens
            .as_deref()
            .map_or(Ok(Value::Null), serde_json::from_str)
            .map_err(|_| invalid())?;
        let meta: Value = meta
            .as_deref()
            .map_or(Ok(Value::Null), serde_json::from_str)
            .map_err(|_| invalid())?;
        let opt = |value: &Value, key: &str| value.get(key).and_then(Value::as_i64);
        let text = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let status = status.unwrap_or_default();
        if status != "ok" && status != "error" {
            return Err(invalid());
        }
        events.push(Event {
            id,
            timestamp,
            kind: {
                let kind = text(&meta, "kind");
                if kind.is_empty() {
                    endpoint.unwrap_or_default()
                } else {
                    kind
                }
            },
            model: model.unwrap_or_default(),
            requested_model: text(&meta, "requestedModel"),
            upstream: provider.unwrap_or_default(),
            input_tokens: input,
            output_tokens: output,
            cached_tokens: opt(&tokens, "cachedTokens"),
            cache_creation_tokens: opt(&tokens, "cacheCreationTokens"),
            cache_creation_1h_tokens: opt(&tokens, "cacheCreation1hTokens"),
            reasoning_tokens: opt(&tokens, "reasoningTokens"),
            cost,
            duration_ms: opt(&meta, "durationMs").unwrap_or(0),
            status,
            status_code: opt(&meta, "statusCode"),
            finish_reason: text(&meta, "finishReason"),
            tool_calls: opt(&meta, "toolCalls"),
            failover_from: text(&meta, "failoverFrom"),
            client: text(&meta, "client"),
            tokens_saved: opt(&tokens, "tokensSaved").unwrap_or(0),
            rtk_original_tokens: opt(&tokens, "rtkOriginalTokens").unwrap_or(0),
            rtk_category_counts: meta
                .get("rtkCategoryCounts")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default(),
            api_key_id: text(&meta, "apiKeyId"),
            api_key_name: text(&meta, "apiKeyName"),
            api_key_display: client_key.unwrap_or_default(),
        });
    }
    Ok(events)
}

/// Doctor line for the A1 store: read-only, no migration side
/// effect. Absent/corrupt/disabled states are explicit, never
/// a silent empty store.
/// Counts-only RTK savings suffix for doctor, from the JSONL
/// scan (the fallback source in every doctor state; when
/// reconciled it equals the DB). Empty when nothing saved,
/// so default doctor output is byte-identical.
fn rtk_doctor_suffix(data_dir: &Path) -> String {
    let probe = ActivityStore {
        dir: data_dir.to_path_buf(),
        activity_dir: data_dir.join("activity"),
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
        read_fallbacks: std::cell::Cell::new(0),
        db_lagging: std::cell::Cell::new(false),
        last_retention_ms: 0,
    };
    let (events, _) = probe.scan_events();
    let saved: i64 = events.iter().map(|e| e.tokens_saved).sum();
    if saved <= 0 {
        return String::new();
    }
    let mut per_filter: BTreeMap<&str, i64> = BTreeMap::new();
    for event in &events {
        for (filter, count) in &event.rtk_category_counts {
            *per_filter.entry(filter.as_str()).or_default() += count.tokens_saved;
        }
    }
    let breakdown: Vec<String> = per_filter
        .iter()
        .map(|(filter, tokens)| format!("{filter}:{tokens}"))
        .collect();
    format!("; rtk tokensSaved {saved} [{}]", breakdown.join(", "))
}

#[must_use]
pub fn doctor_line(data_dir: &Path) -> String {
    format!(
        "{}{}",
        doctor_line_inner(data_dir),
        rtk_doctor_suffix(data_dir)
    )
}

fn doctor_line_inner(data_dir: &Path) -> String {
    if std::env::var_os("ROUTER_ACTIVITY_DB").is_some_and(|v| v == "off") {
        return "activity db: disabled (ROUTER_ACTIVITY_DB=off), reads JSONL (rollback)"
            .to_string();
    }
    let activity_dir = data_dir.join("activity");
    let file = activity_dir.join("activity.sqlite3");
    if !file.exists() {
        return format!(
            "activity db: absent at {} (created+backfilled on first serve, reads JSONL until then)",
            file.display()
        );
    }
    let opened =
        rusqlite::Connection::open_with_flags(&file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY);
    let conn = match opened {
        Ok(conn) => conn,
        Err(error) => {
            return format!(
                "activity db: ERROR opening {}: {error} (reads JSONL fallback)",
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
                "activity db: ERROR reading {}: {error} (reads JSONL fallback)",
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
        read_fallbacks: std::cell::Cell::new(0),
        db_lagging: std::cell::Cell::new(false),
        last_retention_ms: 0,
    };
    let (events, corrupt) = probe.scan_events();
    let jsonl_input: i64 = events.iter().map(|e| e.input_tokens).sum();
    let jsonl_output: i64 = events.iter().map(|e| e.output_tokens).sum();
    let row_count = usize::try_from(rows).unwrap_or(usize::MAX);
    let reconciled = row_count == events.len() && input == jsonl_input && output == jsonl_output;
    // Direction matters: backfill only ADDS missing rows, so
    // it heals JSONL-ahead but never DB-ahead (the old
    // prune/clear order left exactly that state and doctor
    // falsely promised a backfill cure).
    let reconciliation = if reconciled {
        "reconciled".to_string()
    } else if row_count < events.len() {
        "NOT reconciled (JSONL ahead; backfill on next serve)".to_string()
    } else if row_count > events.len() {
        "NOT reconciled (DB ahead of JSONL; backfill will not remove DB rows — operator prune/clear to reconcile)".to_string()
    } else {
        "NOT reconciled (counts match, token sums differ; backfill will not rewrite existing rows)"
            .to_string()
    };
    format!(
        "activity db: sqlite {} {} reads sqlite-primary (JSONL fallback/rollback) \
         rows {rows} jsonl {} corrupt {corrupt} backups {} {}; \
         retention details 30d/newest {DETAIL_MAX_ROWS}, ledger operator-prune both stores",
        rusqlite::version(),
        file.display(),
        events.len(),
        probe.backup_count(),
        reconciliation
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
    fn rtk_tokens_saved_round_trip_and_defaults_absent() {
        let dir = temp_dir("rtk-stats");
        let tz = Tz::fixed(0);
        let now = days_from_civil(2026, 12, 22) * 86_400_000;
        let mut categories = crate::rtk::CategoryCounts::new();
        categories.insert(
            "git-status".to_string(),
            crate::rtk::CategoryCount {
                count: 2,
                tokens_saved: 180,
                compressed_outputs: 2,
            },
        );
        {
            let mut store = ActivityStore::open_with_tz(&dir, tz.clone());
            store.record(
                Input {
                    kind: "chat".to_string(),
                    model: "big-pickle".to_string(),
                    requested_model: "big-pickle".to_string(),
                    upstream: "zen".to_string(),
                    status: "ok".to_string(),
                    tokens_saved: 200,
                    rtk_original_tokens: 1000,
                    rtk_category_counts: categories.clone(),
                    ..Input::default()
                },
                now,
            );
            store.record(
                Input {
                    kind: "chat".to_string(),
                    model: "big-pickle".to_string(),
                    requested_model: "big-pickle".to_string(),
                    upstream: "zen".to_string(),
                    status: "ok".to_string(),
                    ..Input::default()
                },
                now + 1000,
            );
            assert_eq!(store.stats("all", now + 2000).total_tokens_saved, 200);
        }
        // JSONL: saver row carries counts, default row absent.
        let jsonl = std::fs::read_dir(dir.join("activity"))
            .unwrap()
            .filter_map(Result::ok)
            .find(|e| e.file_name().to_string_lossy().starts_with("events-"))
            .map(|e| std::fs::read_to_string(e.path()).unwrap())
            .unwrap();
        let lines: Vec<&str> = jsonl.lines().collect();
        assert!(lines[0].contains(r#""tokensSaved":200"#), "{}", lines[0]);
        assert!(lines[0].contains(r#""rtkCategoryCounts":{"git-status""#));
        assert!(!lines[1].contains("tokensSaved"), "{}", lines[1]);
        assert!(!lines[1].contains("rtkCategoryCounts"));
        // Reopen: SQLite primary read reconstructs both.
        let store = ActivityStore::open_with_tz(&dir, tz);
        let events = store.get_all_events();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].tokens_saved, 200);
        assert_eq!(events[0].rtk_original_tokens, 1000);
        assert_eq!(events[0].rtk_category_counts, categories);
        assert_eq!(events[1].tokens_saved, 0);
        assert!(events[1].rtk_category_counts.is_empty());
        assert!(doctor_line(&dir).contains("rtk tokensSaved 200 [git-status:180]"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_dedupes_and_clears_cached_zero() {
        let dir = temp_dir("import");
        let mut store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
        let now = days_from_civil(2026, 12, 22) * 86_400_000;
        let mut first = event(1, now, "ok");
        first.cached_tokens = Some(0);
        assert_eq!(store.import_events(vec![first.clone()], false).unwrap(), 1);
        assert_eq!(store.import_events(vec![first], false).unwrap(), 0);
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
            assert!(
                report.state.starts_with("sqlite-primary"),
                "{}",
                report.state
            );
            assert_eq!(report.read_source, "sqlite");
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
        let (pruned, carried) = store.prune_before(now + 500, false).unwrap();
        assert_eq!((pruned, carried), (1, 15));
        let report = store.db_report();
        assert_eq!(report.history_rows, 1);
        assert!(report.reconciled, "{report:?}");
        let (size, reclaimable, vacuum_ok) = store.vacuum_db();
        assert!(vacuum_ok);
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
    fn a1_locked_db_prune_clear_import_abort_before_jsonl() {
        // Snap blocker: prune/clear rewrote JSONL first, then
        // the locked-DB delete failed silently — success with
        // pruned=2, JSONL gone, rows resurrected from DB.
        // Now the DB delete is first/one-tx and aborts.
        let dir = temp_dir("a1-locked-destructive");
        let now = days_from_civil(2026, 12, 22) * 86_400_000 + 3_600_000;
        let mut store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
        for offset in [0, 1000] {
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
                now + offset,
            );
        }
        assert_eq!(store.db_report().history_rows, 2);
        let jsonl_file = dir.join("activity").join("events-2026-12.jsonl");
        let jsonl_before = std::fs::read_to_string(&jsonl_file).unwrap();
        assert_eq!(jsonl_before.lines().count(), 2);

        let locker = rusqlite::Connection::open(store.db_file()).unwrap();
        locker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        // Prune aborts: JSONL intact, counts unchanged.
        assert!(store.prune_before(now + 2000, false).is_err());
        assert_eq!(std::fs::read_to_string(&jsonl_file).unwrap(), jsonl_before);
        assert_eq!(store.stats("all", now + 2000).total_requests, 2);
        assert_eq!(store.get_all_events().len(), 2);
        // Clear aborts the same way.
        assert!(store.clear().is_err());
        assert_eq!(std::fs::read_to_string(&jsonl_file).unwrap(), jsonl_before);
        assert_eq!(store.stats("all", now + 2000).total_requests, 2);
        // Import-replace aborts before accepting anything.
        assert!(
            store
                .import_events(vec![event(9, now + 3000, "ok")], true)
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&jsonl_file).unwrap(), jsonl_before);
        assert_eq!(store.stats("all", now + 2000).total_requests, 2);
        locker.execute_batch("ROLLBACK").unwrap();
        drop(locker);

        // After unlock the same prune succeeds in both stores.
        let (pruned, carried) = store.prune_before(now + 2000, false).unwrap();
        assert_eq!((pruned, carried), (2, 30));
        let report = store.db_report();
        assert_eq!(report.history_rows, 0);
        assert_eq!(report.detail_rows, 0);
        assert_eq!(report.daily_rows, 0);
        assert_eq!(report.jsonl_events, 0);
        assert!(report.reconciled, "{report:?}");
        // Import-replace and clear succeed unlocked too.
        assert_eq!(
            store
                .import_events(vec![event(9, now + 3000, "ok")], true)
                .unwrap(),
            1
        );
        assert_eq!(store.db_report().history_rows, 1);
        store.clear().unwrap();
        assert_eq!(store.db_report().history_rows, 0);
        assert_eq!(store.db_report().jsonl_events, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a1_doctor_db_ahead_wording_not_backfill() {
        // DB rows with JSONL gone (the old prune order's
        // residue): doctor must not promise a backfill cure.
        let dir = temp_dir("a1-doctor-ahead");
        let now = days_from_civil(2026, 12, 22) * 86_400_000 + 3_600_000;
        {
            let mut store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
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
        }
        std::fs::remove_file(dir.join("activity").join("events-2026-12.jsonl")).unwrap();
        let doctor = doctor_line(&dir);
        assert!(doctor.contains("DB ahead of JSONL"), "{doctor}");
        assert!(doctor.contains("will not remove DB rows"), "{doctor}");
        assert!(!doctor.contains("backfill on next serve"), "{doctor}");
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
        assert!(line.contains("reads JSONL"), "{line}");
    }

    #[test]
    fn a1_read_switch_parity_primary_and_backfill() {
        // Seeded JSONL only (incl. apiKey snapshot + Option
        // fields): DB read must equal JSONL read exactly, then
        // keep serving after the JSONL files are gone.
        let dir = temp_dir("a1-readswitch");
        let activity = dir.join("activity");
        std::fs::create_dir_all(&activity).unwrap();
        let now = days_from_civil(2026, 12, 22) * 86_400_000 + 3_600_000;
        let mut seeded = vec![event(1, now, "ok"), event(2, now + 1000, "error")];
        seeded[0].cached_tokens = Some(0);
        seeded[0].status_code = Some(200);
        seeded[0].api_key_id = "key-1".to_string();
        seeded[0].api_key_name = "laptop".to_string();
        seeded[0].api_key_display = "sk-a•••1234".to_string();
        seeded[1].tool_calls = Some(3);
        let mut text = String::new();
        for e in &seeded {
            text.push_str(&go_marshal(e).unwrap());
            text.push('\n');
        }
        std::fs::write(activity.join("events-2026-12.jsonl"), text).unwrap();
        {
            let store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
            assert_eq!(store.read_source(), "sqlite");
            assert_eq!(store.get_all_events(), seeded);
            assert_eq!(store.get_events(1, "all", now + 2000)[0].id, 2);
            let stats = store.stats("all", now + 2000);
            assert_eq!(stats.total_requests, 2);
            assert_eq!(stats.per_model["big-pickle"].requests, 2);
        }
        // Delete one history row + all JSONL: reopen backfills
        // nothing (JSONL gone) but the surviving row still
        // reads primary; then restore JSONL and the missing
        // row is backfilled idempotently.
        let conn = rusqlite::Connection::open(activity.join("activity.sqlite3")).unwrap();
        conn.execute("DELETE FROM usageHistory WHERE id=2", [])
            .unwrap();
        drop(conn);
        let jsonl = activity.join("events-2026-12.jsonl");
        let saved = std::fs::read(&jsonl).unwrap();
        std::fs::remove_file(&jsonl).unwrap();
        {
            let store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
            assert_eq!(store.get_all_events(), seeded[..1]);
        }
        std::fs::write(&jsonl, saved).unwrap();
        let store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
        assert_eq!(store.get_all_events(), seeded);
        assert!(store.db_report().reconciled);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a1_corrupt_db_falls_back_to_jsonl() {
        let dir = temp_dir("a1-corrupt");
        let activity = dir.join("activity");
        std::fs::create_dir_all(&activity).unwrap();
        let now = days_from_civil(2026, 12, 22) * 86_400_000;
        let seeded = event(1, now, "ok");
        std::fs::write(
            activity.join("events-2026-12.jsonl"),
            format!("{}\n", go_marshal(&seeded).unwrap()),
        )
        .unwrap();
        std::fs::write(activity.join("activity.sqlite3"), b"not a database at all").unwrap();
        let store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
        assert_eq!(store.read_source(), "jsonl");
        assert!(store.db_report().state.contains("JSONL fallback"));
        assert_eq!(store.get_all_events(), vec![seeded]);
        let doctor = doctor_line(&dir);
        assert!(doctor.contains("fallback"), "{doctor}");
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a1_detail_retention_bounds_without_history_loss() {
        // Old event (>30d before real now): detail row pruned
        // on open, history read intact.
        let dir = temp_dir("a1-retention");
        let old = days_from_civil(2025, 1, 1) * 86_400_000;
        {
            let mut store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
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
                old,
            );
            assert_eq!(store.db_report().detail_rows, 1);
        }
        let store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
        let report = store.db_report();
        assert_eq!(report.detail_rows, 0, "{report:?}");
        assert_eq!(report.history_rows, 1);
        assert_eq!(store.get_all_events().len(), 1);
        assert_eq!(store.stats("all", old).total_requests, 1);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a1_parity_projection_generated_events() {
        // Deterministic generator (seed 20261224): SQLite
        // primary read == JSONL read, field for field.
        let dir = temp_dir("a1-parity-gen");
        let activity = dir.join("activity");
        std::fs::create_dir_all(&activity).unwrap();
        let base = days_from_civil(2026, 12, 1) * 86_400_000;
        let mut state = 20_261_224_u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            state >> 33
        };
        let mut seeded = Vec::new();
        for id in 1..=240_i64 {
            let mut e = event(
                id,
                base + id * 61_000,
                if next() % 5 == 0 { "error" } else { "ok" },
            );
            e.input_tokens = i64::try_from(next() % 5000).unwrap();
            e.output_tokens = i64::try_from(next() % 2000).unwrap();
            e.cached_tokens = (next() % 3 != 0).then(|| i64::try_from(next() % 900).unwrap());
            e.reasoning_tokens = (next() % 4 != 0).then(|| i64::try_from(next() % 300).unwrap());
            e.cost = f64::from(u32::try_from(next() % 1000).unwrap()) / 1000.0;
            e.duration_ms = i64::try_from(next() % 9000).unwrap();
            e.status_code = (next() % 2 == 0).then_some(200);
            e.tool_calls = (next() % 3 == 0).then(|| i64::try_from(next() % 5).unwrap());
            if next() % 3 == 0 {
                e.api_key_id = format!("key-{}", next() % 7);
                e.api_key_name = "gen".to_string();
                e.api_key_display = "sk-g•••0000".to_string();
            }
            seeded.push(e);
        }
        let mut text = String::new();
        for e in &seeded {
            text.push_str(&go_marshal(e).unwrap());
            text.push('\n');
        }
        std::fs::write(activity.join("events-2026-12.jsonl"), text).unwrap();
        let store = ActivityStore::open_with_tz(&dir, Tz::fixed(0));
        assert_eq!(store.get_all_events(), seeded);
        assert_eq!(store.stats("all", base).total_requests, 240);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn posix_tz_parsing() {
        assert_eq!(parse_posix_tz("WIB-7"), Some(Tz::Fixed(7 * 3600)));
        assert_eq!(parse_posix_tz("EST5"), Some(Tz::Fixed(-5 * 3600)));
        assert_eq!(parse_posix_tz("CST-8:30"), Some(Tz::Fixed(8 * 3600 + 1800)));
        assert_eq!(parse_posix_tz("UTC"), None);
    }
}
