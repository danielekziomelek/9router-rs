//! Client API keys: storage + dashboard CRUD (unit 1a-i).
//!
//! Ported from 9router-go `internal/handlers/dashboard/apikeys*.go`
//! @ `82f140b` (recorded with rust-anything; counts in
//! `docs/PORTING.md`), with Jayden/Pax-approved divergences:
//!
//! - Secrets are minted server-side only (`sk-` + 64 hex from 32
//!   OS-random bytes), shown once in the create/rotate response,
//!   and stored only as a SHA-256 hash + masked display. Go
//!   stores plaintext and reveals it to dashboard callers; here
//!   the list always answers `key: ""`, which the vendored UI
//!   already handles (reveal button hidden, copy errors honestly
//!   instead of copying the mask).
//! - No caller-supplied secret or id on create (Go accepts both).
//! - Governance fields (`tokenQuota`, `contextLimit`, budgets,
//!   rate limits, allowlists, plans, expiry) are NOT stored in
//!   1a-i: accepting-and-ignoring them would silently lie, so a
//!   create/policy write carrying them is an explicit 501 named
//!   gap. List governance columns read 0/empty, which is the
//!   truth while nothing is enforced.
//! - Enforcement (`/v1/*` key check, dashboard session, bind
//!   revisit) is unit 1a-ii; this unit only makes revocation
//!   immediate by construction: every lookup reads the DB, there
//!   is no auth cache to invalidate.
//! - Pre-login reachability (Pax round-2 blocker): until the
//!   1a-iii dashboard session exists, every `/api/keys*` route
//!   is loopback-only at the HTTP edge ([`guard`]): peer must
//!   be loopback (unknown peer fails closed), `Host` must be a
//!   loopback/localhost authority (DNS-rebinding), and
//!   `Origin`/`Referer`/`Sec-Fetch-Site`, when present, must be
//!   same-origin (browser-to-loopback CSRF). Headerless loopback
//!   callers (curl device probe) still work. The bind gate
//!   already refuses non-loopback binds while auth is off; this
//!   guard is the second layer, and 1a-iii session auth
//!   replaces/augments it rather than removing the peer check
//!   silently.
//!
//! Storage is a separate `<data_dir>/keys.sqlite3` (0600, WAL,
//! `synchronous=FULL`), not the activity DB, so the activity
//! rollback (`ROUTER_ACTIVITY_DB=off`, delete/rename) can never
//! take credentials with it. `config.json` is untouched. Before
//! every mutation the DB is snapshotted with `VACUUM INTO` to
//! numbered 0600 backups (`keys.sqlite3.bak.1..3`, retention 3);
//! a failed backup fails the mutation rather than proceeding
//! unbacked. Snapshots coalesce within 60s so a mutation burst
//! cannot rotate away every good backup or churn disk; the
//! newest snapshot is then at most 60s stale. Secrets are
//! never logged.

use std::io::Read as _;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

/// Go `maxAPIKeyNameLen` / `maxAPIKeyNoteLen` (bytes).
const MAX_NAME_LEN: usize = 100;
const MAX_NOTE_LEN: usize = 500;
/// Go `maxBulkDeleteIDs`.
const MAX_BULK_DELETE: usize = 50;
const BACKUP_RETENTION: usize = 3;
/// Snapshot coalescing window: a burst of mutations reuses a
/// snapshot younger than this instead of rotating retention away.
const BACKUP_COALESCE: Duration = Duration::from_secs(60);

pub const GOVERNANCE_GAP: &str = "per-key governance (quota/budget/rate limits/allowlists/plans/expiry) is not implemented yet; the key was not created or changed";
pub const POLICY_GAP: &str = "per-key policy editing is not implemented yet (name/note edits only)";
pub const MODELS_GAP: &str = "per-key model allowlists are not implemented yet";
pub const BUDGET_GAP: &str = "per-key budgets are not implemented yet";
pub const PLANS_GAP: &str = "key plan templates are not implemented yet";
pub const IMPORT_GAP: &str =
    "importing a caller-supplied key secret is not supported; create a key to mint one";
pub const RESET_QUOTA_GAP: &str = "per-key quota reset is not implemented yet (no quota is stored)";

/// One keys outcome: HTTP status + JSON body (Go shapes).
#[derive(Debug, Clone, PartialEq)]
pub struct KeysOutcome {
    pub status: u16,
    pub body: Value,
}

fn ok(body: Value) -> KeysOutcome {
    KeysOutcome { status: 200, body }
}

/// Go `handlerutil.WriteJSONError` envelope (same derivation as
/// `dashboard_writes::error`).
fn error(status: u16, message: &str) -> KeysOutcome {
    let (typ, code) = match status {
        400 => ("invalid_request_error", "bad_request"),
        401 => ("authentication_error", "invalid_api_key"),
        403 => ("permission_error", "forbidden"),
        404 => ("invalid_request_error", "model_not_found"),
        500 => ("server_error", "internal_server_error"),
        _ => ("invalid_request_error", ""),
    };
    let code = if code.is_empty() {
        status.to_string()
    } else {
        code.to_string()
    };
    KeysOutcome {
        status,
        body: json!({"error": {"message": message, "type": typ, "code": code}}),
    }
}

fn gap(message: &str) -> KeysOutcome {
    error(501, message)
}

/// Go `keikey.Mask`: first 4 + last 4 chars, bullets between,
/// total length preserved; `***` at 12 chars or fewer.
pub fn mask_secret(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() <= 12 {
        return "***".to_string();
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}{}{suffix}", "•".repeat(chars.len() - 8))
}

/// Constant-time equality for hash comparison (1a-ii lookup;
/// here so the storage contract is testable now).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// OS randomness, fail-closed: minting a credential from a weak
/// fallback is worse than failing the create.
fn random_bytes<const N: usize>() -> std::io::Result<[u8; N]> {
    let mut bytes = [0u8; N];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// Mint `(id, secret)`: uuid-v4-shaped id, `sk-` + 256-bit hex
/// secret (Go's `sk-` prefix, wider entropy than Go's uuid hex).
pub fn mint() -> std::io::Result<(String, String)> {
    let mut id = random_bytes::<16>()?;
    id[6] = (id[6] & 0x0f) | 0x40;
    id[8] = (id[8] & 0x3f) | 0x80;
    let id = format!(
        "{}-{}-{}-{}-{}",
        hex(&id[0..4]),
        hex(&id[4..6]),
        hex(&id[6..8]),
        hex(&id[8..10]),
        hex(&id[10..16])
    );
    let secret = format!("sk-{}", hex(&random_bytes::<32>()?));
    Ok((id, secret))
}

/// RFC3339 UTC, second precision (Go `time.RFC3339` on UTC now).
pub fn rfc3339_utc(now_ms: i64) -> String {
    let secs = now_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

#[derive(Debug, Clone, PartialEq)]
struct KeyRow {
    id: String,
    key_display: String,
    /// None = SQL NULL (Go list renders null); an explicitly
    /// cleared name is Some("") and renders "" (recorded parity).
    name: Option<String>,
    note: String,
    machine_id: String,
    is_active: i64,
    created_at: String,
    expires_at: String,
    last_used_at: String,
    used_count: i64,
}

impl KeyRow {
    /// Go list row shape. `key` is always empty (hash-at-rest
    /// divergence); governance columns are the stored truth:
    /// nothing configured, nothing enforced.
    fn view(&self) -> Value {
        let or_null = |s: &str| {
            if s.is_empty() { Value::Null } else { json!(s) }
        };
        json!({
            "access": {"restricted": false, "allow": []},
            "id": self.id,
            "key": "",
            "keyDisplay": self.key_display,
            "name": self.name,
            "machineId": or_null(&self.machine_id),
            "isActive": self.is_active,
            "createdAt": self.created_at,
            "rateLimitRpm": 0, "rateLimitTpm": 0, "rateLimitConcurrency": 0,
            "rateLimitRph": 0, "rateLimitRpd": 0,
            "tokenQuota": 0, "queueTimeoutMs": 0,
            "limitMicros": 0, "limitTokens": 0, "budgetPeriod": "",
            "alertPct": 0, "hardCutoff": false, "planId": "",
            "maxBudgetPerSession": 0, "maxIterations": 0,
            "requireSessionID": false,
            "tempBudgetIncreaseMicros": 0, "tempBudgetExpiry": "",
            "contextLimit": 0,
            "expiresAt": self.expires_at,
            "lastUsedAt": self.last_used_at,
            "usedCount": self.used_count,
            "metadata": "",
            "note": self.note,
            "usedTokens": 0,
        })
    }
}

/// The keys store: one SQLite connection under the caller's
/// mutex (same pattern as the activity store).
pub struct KeyStore {
    conn: rusqlite::Connection,
    path: PathBuf,
}

fn set_0600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

impl KeyStore {
    pub fn db_path(data_dir: &Path) -> PathBuf {
        data_dir.join("keys.sqlite3")
    }

    /// Open (creating 0600 first so the file never exists with
    /// looser permissions) and apply the additive schema.
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        let path = Self::db_path(data_dir);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        if !path.exists() {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            options.open(&path).map_err(|e| e.to_string())?;
        }
        set_0600(&path);
        let conn = rusqlite::Connection::open(&path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; \
             PRAGMA busy_timeout=5000; \
             PRAGMA synchronous=FULL; \
             PRAGMA foreign_keys=ON; \
             CREATE TABLE IF NOT EXISTS apiKeys (\
               id TEXT PRIMARY KEY, \
               keyHash TEXT NOT NULL UNIQUE, \
               keyDisplay TEXT NOT NULL, \
               name TEXT, \
               note TEXT NOT NULL DEFAULT '', \
               machineId TEXT NOT NULL DEFAULT '', \
               isActive INTEGER NOT NULL DEFAULT 1, \
               createdAt TEXT NOT NULL, \
               updatedAt TEXT NOT NULL DEFAULT '', \
               expiresAt TEXT NOT NULL DEFAULT '', \
               lastUsedAt TEXT NOT NULL DEFAULT '', \
               usedCount INTEGER NOT NULL DEFAULT 0);",
        )
        .map_err(|e| e.to_string())?;
        // WAL sidecars carry the same hashes; keep them 0600 too.
        set_0600(&path.with_extension("sqlite3-wal"));
        set_0600(&path.with_extension("sqlite3-shm"));
        Ok(Self { conn, path })
    }

    /// Numbered 0600 snapshot before a mutation (retention 3).
    fn backup(&self) -> Result<(), String> {
        let bak = |n: usize| self.path.with_extension(format!("sqlite3.bak.{n}"));
        // Coalesce bursts: a snapshot younger than the window
        // already covers this mutation's pre-state closely
        // enough; rotating on every write would let 3 rapid
        // mutations evict every older good backup. A failed
        // snapshot still fails the mutation (below).
        if let Ok(meta) = std::fs::metadata(bak(1))
            && let Ok(modified) = meta.modified()
            && modified.elapsed().is_ok_and(|age| age < BACKUP_COALESCE)
        {
            return Ok(());
        }
        let _ = std::fs::remove_file(bak(BACKUP_RETENTION));
        for n in (1..BACKUP_RETENTION).rev() {
            let _ = std::fs::rename(bak(n), bak(n + 1));
        }
        let dest = bak(1);
        let _ = std::fs::remove_file(&dest);
        self.conn
            .execute("VACUUM INTO ?1", [dest.to_string_lossy().as_ref()])
            .map_err(|e| format!("keys backup failed: {e}"))?;
        set_0600(&dest);
        Ok(())
    }

    fn rows(&self) -> Result<Vec<KeyRow>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, keyDisplay, name, note, machineId, isActive, \
                 createdAt, expiresAt, lastUsedAt, usedCount \
                 FROM apiKeys ORDER BY createdAt DESC, rowid DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(KeyRow {
                    id: row.get(0)?,
                    key_display: row.get(1)?,
                    name: row.get(2)?,
                    note: row.get(3)?,
                    machine_id: row.get(4)?,
                    is_active: row.get(5)?,
                    created_at: row.get(6)?,
                    expires_at: row.get(7)?,
                    last_used_at: row.get(8)?,
                    used_count: row.get(9)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    fn exists(&self, id: &str) -> Result<bool, String> {
        self.conn
            .query_row("SELECT COUNT(*) FROM apiKeys WHERE id = ?1", [id], |r| {
                r.get::<_, i64>(0)
            })
            .map(|n| n > 0)
            .map_err(|e| e.to_string())
    }

    /// (total, active) for doctor; counts only, never secrets.
    pub fn counts(&self) -> Result<(i64, i64), String> {
        self.conn
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(isActive),0) FROM apiKeys",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| e.to_string())
    }

    /// 1a-ii lookup seam: resolve a presented secret to its row
    /// id iff active and unexpired at `now_rfc3339`. Reads the
    /// DB every call (revocation is immediate; no cache), and
    /// the hash compare is constant-time.
    pub fn lookup_active(&self, secret: &str, now_rfc3339: &str) -> Option<String> {
        let hash = router_core::sha256::sha256_hex(secret.as_bytes());
        let row = self.conn.query_row(
            "SELECT id, keyHash, isActive, expiresAt FROM apiKeys WHERE keyHash = ?1",
            [&hash],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        );
        let (id, stored, is_active, expires_at) = row.ok()?;
        if !constant_time_eq(stored.as_bytes(), hash.as_bytes()) || is_active != 1 {
            return None;
        }
        if !expires_at.is_empty() && expires_at.as_str() <= now_rfc3339 {
            return None;
        }
        Some(id)
    }
}

/// Doctor line: state/count only.
pub fn doctor_line(data_dir: &Path) -> String {
    let path = KeyStore::db_path(data_dir);
    if !path.exists() {
        return "keys: none (auth off until first key)".to_string();
    }
    match KeyStore::open(data_dir).and_then(|store| store.counts()) {
        Ok((0, _)) => "keys: none (auth off until first key)".to_string(),
        Ok((total, active)) => {
            format!("keys: {total} stored, {active} active (enforcement in 1a-ii)")
        }
        Err(e) => format!("keys: ERROR reading {}: {e}", path.display()),
    }
}

/// 500 outcome when the keys DB could not open at startup.
pub fn store_unavailable(reason: Option<&str>) -> KeysOutcome {
    error(
        500,
        &format!(
            "keys store unavailable: {}",
            reason.unwrap_or("unknown error")
        ),
    )
}

/// Pre-login loopback guard for `/api/keys*` (Pax round-2
/// blocker). Pure: the actix edge passes peer + headers.
/// `Err` is a 403 in the existing error envelope. Rules:
/// peer loopback (unknown fails closed); `Host` a
/// loopback/localhost authority; `Origin`/`Referer`, when
/// present, same authority as `Host`; `Sec-Fetch-Site`, when
/// present, `same-origin` or `none`. Absent origin headers
/// pass (curl/device probe, non-browser loopback callers).
pub fn guard(
    peer: Option<IpAddr>,
    host: Option<&str>,
    origin: Option<&str>,
    referer: Option<&str>,
    sec_fetch_site: Option<&str>,
) -> Result<(), KeysOutcome> {
    let forbidden = |why: &str| {
        Err(error(
            403,
            &format!("keys API is loopback-only until dashboard login lands: {why}"),
        ))
    };
    match peer {
        Some(ip) if is_loopback(ip) => {}
        Some(_) => return forbidden("non-loopback peer"),
        None => return forbidden("peer address unknown"),
    }
    let Some(host) = host.map(str::trim).filter(|h| !h.is_empty()) else {
        return forbidden("missing Host header");
    };
    if !host_is_loopback(host) {
        return forbidden("Host is not loopback");
    }
    if let Some(site) = sec_fetch_site.map(str::trim).filter(|v| !v.is_empty())
        && !matches!(site, "same-origin" | "none")
    {
        return forbidden("cross-origin fetch");
    }
    for (name, value) in [("Origin", origin), ("Referer", referer)] {
        if let Some(value) = value.map(str::trim).filter(|v| !v.is_empty())
            && !origin_matches_host(value, host)
        {
            return forbidden(&format!("{name} is not same-origin"));
        }
    }
    Ok(())
}

fn is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// Hostname part of an authority (`host`, `host:port`,
/// `[::1]:port`), lowercased; `None` on userinfo/garbage.
fn authority_host(authority: &str) -> Option<String> {
    let authority = authority.trim();
    if authority.is_empty() || authority.contains('@') || authority.contains('/') {
        return None;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        if !tail.is_empty()
            && !tail
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        return Some(host.to_ascii_lowercase());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => (h, Some(p)),
        _ => (authority, None),
    };
    let _ = port;
    if host.is_empty() || host.contains(':') {
        return None;
    }
    Some(host.trim_end_matches('.').to_ascii_lowercase())
}

fn host_is_loopback(host: &str) -> bool {
    let Some(name) = authority_host(host) else {
        return false;
    };
    name == "localhost"
        || name.ends_with(".localhost")
        || name.parse::<IpAddr>().is_ok_and(is_loopback)
}

/// `Origin`/`Referer` value must be http(s) with the same
/// authority as `Host` (port included; default-port spellings
/// of the same authority are not equated — the dashboard and
/// curl both send the authority they dialed).
fn origin_matches_host(value: &str, host: &str) -> bool {
    let Some((scheme, rest)) = value.split_once("://") else {
        return false;
    };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority.eq_ignore_ascii_case(host.trim())
}

fn parse_object(body: &str) -> Option<serde_json::Map<String, Value>> {
    if body.trim().is_empty() {
        return Some(serde_json::Map::new());
    }
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// Governance fields a create/policy body may carry. Presence
/// with a non-zero/non-empty value is a 501 in 1a-i; explicit
/// zeros (the UI policy modal sends them) are the truth already.
const GOVERNANCE_FIELDS: &[&str] = &[
    "tokenQuota",
    "contextLimit",
    "limitMicros",
    "limitTokens",
    "budgetPeriod",
    "alertPct",
    "hardCutoff",
    "rateLimitRpm",
    "rateLimitRph",
    "rateLimitRpd",
    "rateLimitTpm",
    "rateLimitConcurrency",
    "queueTimeoutMs",
    "expiresAt",
    "metadata",
    "planId",
    "access",
    "models",
    "maxBudgetPerSession",
    "maxIterations",
    "requireSessionID",
    "tempBudgetIncreaseMicros",
    "tempBudgetExpiry",
];

fn governance_present(map: &serde_json::Map<String, Value>) -> bool {
    GOVERNANCE_FIELDS.iter().any(|field| match map.get(*field) {
        None | Some(Value::Null) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => {
            o.get("restricted").and_then(Value::as_bool) == Some(true)
                || o.get("allow")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
        }
    })
}

/// Negative-limit validation Go runs before the governance
/// question (`mergeLimit` / `validateCreateKeyBudget`).
fn validate_limits(map: &serde_json::Map<String, Value>) -> Option<KeysOutcome> {
    for field in ["tokenQuota", "contextLimit"] {
        if let Some(v) = map.get(field) {
            match v.as_i64() {
                Some(n) if n < 0 => {
                    return Some(error(
                        400,
                        &format!("{field}: must be zero (unlimited) or a positive count"),
                    ));
                }
                Some(_) => {}
                None => return Some(error(400, "invalid JSON")),
            }
        }
    }
    if let Some(v) = map.get("limitMicros") {
        match v.as_i64() {
            Some(n) if n < 0 => {
                return Some(error(400, "limitMicros: must be zero or a positive amount"));
            }
            Some(_) => {}
            None => return Some(error(400, "invalid JSON")),
        }
    }
    if let Some(period) = map.get("budgetPeriod") {
        match period.as_str() {
            Some(p)
                if !p.trim().is_empty()
                    && !matches!(p.trim(), "daily" | "weekly" | "monthly" | "total") =>
            {
                return Some(error(
                    400,
                    "budgetPeriod: must be daily, weekly, monthly or total",
                ));
            }
            Some(_) => {}
            None => return Some(error(400, "invalid JSON")),
        }
    }
    None
}

fn string_field(
    map: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<Option<String>, KeysOutcome> {
    match map.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(error(400, "invalid JSON")),
    }
}

/// The recorded core: one dashboard keys operation against the
/// store. `mint`/`now` are injected so recordings are
/// deterministic; HTTP passes [`mint`] + wall clock.
pub fn apply_op(
    store: &mut KeyStore,
    op: &str,
    id: &str,
    body: &str,
    now_rfc3339: &str,
    mint: &dyn Fn() -> std::io::Result<(String, String)>,
) -> KeysOutcome {
    match op {
        "list" => match store.rows() {
            Ok(rows) => ok(Value::Array(rows.iter().map(KeyRow::view).collect())),
            Err(e) => error(500, &e),
        },
        "create" => create(store, body, now_rfc3339, mint),
        "delete" => {
            if id.is_empty() {
                return error(400, "missing apiKey id");
            }
            mutate(store, |store| {
                store
                    .conn
                    .execute("DELETE FROM apiKeys WHERE id = ?1", [id])
                    .map_err(|e| e.to_string())?;
                Ok(ok(json!({"status": "ok", "success": true, "id": id})))
            })
        }
        "bulk_delete" => bulk_delete(store, body),
        "toggle" => toggle(store, id, body, now_rfc3339),
        "rotate" => rotate(store, id, now_rfc3339, mint),
        "update" => update_labels(store, id, body, now_rfc3339),
        "import" => gap(IMPORT_GAP),
        "reset_quota" => gap(RESET_QUOTA_GAP),
        "models_get" | "models_put" => gap(MODELS_GAP),
        "budget" => gap(BUDGET_GAP),
        "plans" => gap(PLANS_GAP),
        _ => error(404, "not found"),
    }
}

fn mutate(
    store: &mut KeyStore,
    f: impl FnOnce(&mut KeyStore) -> Result<KeysOutcome, String>,
) -> KeysOutcome {
    if let Err(e) = store.backup() {
        return error(500, &e);
    }
    match f(store) {
        Ok(outcome) => outcome,
        Err(e) => error(500, &e),
    }
}

fn create(
    store: &mut KeyStore,
    body: &str,
    now: &str,
    mint: &dyn Fn() -> std::io::Result<(String, String)>,
) -> KeysOutcome {
    let Some(map) = parse_object(body) else {
        return error(400, "invalid JSON");
    };
    // Divergence: no caller-supplied secret or id.
    for field in ["key", "id"] {
        match string_field(&map, field) {
            Ok(Some(s)) if !s.is_empty() => {
                return error(
                    400,
                    "caller-supplied key/id is not accepted; the secret is minted server-side",
                );
            }
            Ok(_) => {}
            Err(outcome) => return outcome,
        }
    }
    let name = match string_field(&map, "name") {
        Ok(name) => name.unwrap_or_default().trim().to_string(),
        Err(outcome) => return outcome,
    };
    if name.len() > MAX_NAME_LEN {
        return error(400, "name is too long");
    }
    let machine_id = match string_field(&map, "machineId") {
        Ok(machine_id) => machine_id.unwrap_or_default(),
        Err(outcome) => return outcome,
    };
    if let Some(outcome) = validate_limits(&map) {
        return outcome;
    }
    if governance_present(&map) {
        return gap(GOVERNANCE_GAP);
    }
    let (id, secret) = match mint() {
        Ok(pair) => pair,
        Err(e) => return error(500, &format!("mint key: {e}")),
    };
    let hash = router_core::sha256::sha256_hex(secret.as_bytes());
    let display = mask_secret(&secret);
    mutate(store, |store| {
        store
            .conn
            .execute(
                "INSERT INTO apiKeys (id, keyHash, keyDisplay, name, machineId, \
                 isActive, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6)",
                rusqlite::params![
                    id,
                    hash,
                    display,
                    if name.is_empty() { None } else { Some(name) },
                    machine_id,
                    now
                ],
            )
            .map_err(|e| e.to_string())?;
        // The secret appears here and in rotate, nowhere else.
        Ok(ok(json!({
            "status": "ok", "success": true, "id": id, "key": secret,
        })))
    })
}

fn bulk_delete(store: &mut KeyStore, body: &str) -> KeysOutcome {
    let Some(map) = parse_object(body) else {
        return error(400, "invalid JSON");
    };
    let ids: Vec<String> = match map.get("ids") {
        Some(Value::Array(items)) => {
            let mut ids = Vec::new();
            for item in items {
                match item.as_str() {
                    Some(s) => ids.push(s.to_string()),
                    None => return error(400, "invalid JSON"),
                }
            }
            ids
        }
        _ => Vec::new(),
    };
    if ids.is_empty() {
        return error(400, "ids[] is required");
    }
    if ids.len() > MAX_BULK_DELETE {
        return error(400, "Bulk delete is limited to 50 keys per request");
    }
    // Per-key semantics (Go): one bad id never aborts the rest.
    mutate(store, |store| {
        let mut deleted: Vec<String> = Vec::new();
        let mut failed: Vec<Value> = Vec::new();
        for id in &ids {
            match store.exists(id) {
                Ok(true) => match store
                    .conn
                    .execute("DELETE FROM apiKeys WHERE id = ?1", [id])
                {
                    Ok(_) => deleted.push(id.clone()),
                    Err(e) => failed.push(json!({"id": id, "error": e.to_string()})),
                },
                Ok(false) => failed.push(json!({"id": id, "error": "Key not found"})),
                Err(e) => failed.push(json!({"id": id, "error": e})),
            }
        }
        // Audit counts only; ids/secrets never logged.
        tracing::info!(
            deleted = deleted.len(),
            failed = failed.len(),
            "bulk key delete"
        );
        Ok(ok(json!({"deleted": deleted, "failed": failed})))
    })
}

fn toggle(store: &mut KeyStore, id: &str, body: &str, now: &str) -> KeysOutcome {
    if id.is_empty() {
        return error(400, "missing apiKey id");
    }
    // Go ignores an unparseable toggle body and flips; a
    // present non-bool isActive leaves the *bool allocated
    // false in encoding/json/v2, so it sets false (fuzz-found).
    let explicit = parse_object(body).and_then(|map| match map.get("isActive") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_bool().unwrap_or(false)),
    });
    let new_status = match explicit {
        Some(status) => status,
        None => match store.rows() {
            Ok(rows) => match rows.iter().find(|row| row.id == id) {
                Some(row) => row.is_active != 1,
                None => return error(404, "api key not found"),
            },
            Err(e) => return error(500, &e),
        },
    };
    mutate(store, |store| {
        store
            .conn
            .execute(
                "UPDATE apiKeys SET isActive = ?1, updatedAt = ?2 WHERE id = ?3",
                rusqlite::params![i64::from(new_status), now, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(ok(json!({
            "status": "ok", "success": true, "id": id, "isActive": new_status,
        })))
    })
}

fn rotate(
    store: &mut KeyStore,
    id: &str,
    now: &str,
    mint: &dyn Fn() -> std::io::Result<(String, String)>,
) -> KeysOutcome {
    if id.is_empty() {
        return error(400, "missing apiKey id");
    }
    match store.exists(id) {
        Ok(true) => {}
        Ok(false) => return error(404, "api key not found"),
        Err(e) => return error(500, &e),
    }
    let (_, secret) = match mint() {
        Ok(pair) => pair,
        Err(e) => return error(500, &format!("mint key: {e}")),
    };
    let hash = router_core::sha256::sha256_hex(secret.as_bytes());
    let display = mask_secret(&secret);
    // Old hash replaced in the same statement: the leaked secret
    // stops resolving on the very next lookup (no cache).
    mutate(store, |store| {
        store
            .conn
            .execute(
                "UPDATE apiKeys SET keyHash = ?1, keyDisplay = ?2, updatedAt = ?3 \
                 WHERE id = ?4",
                rusqlite::params![hash, display, now, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(ok(json!({"status": "ok", "id": id, "key": secret})))
    })
}

fn update_labels(store: &mut KeyStore, id: &str, body: &str, now: &str) -> KeysOutcome {
    if id.is_empty() {
        return error(400, "missing apiKey id");
    }
    let Some(map) = parse_object(body) else {
        return error(400, "invalid JSON");
    };
    let name = match string_field(&map, "name") {
        Ok(name) => name.map(|s| s.trim().to_string()),
        Err(outcome) => return outcome,
    };
    let note = match string_field(&map, "note") {
        Ok(note) => note.map(|s| s.trim().to_string()),
        Err(outcome) => return outcome,
    };
    // Go checks existence before caps (recorded): a missing id
    // is 404 even with an over-long note.
    match store.exists(id) {
        Ok(true) => {}
        Ok(false) => return error(404, "api key not found"),
        Err(e) => return error(500, &e),
    }
    if governance_present(&map) {
        return gap(POLICY_GAP);
    }
    if name.as_ref().is_some_and(|n| n.len() > MAX_NAME_LEN) {
        return error(400, "name is too long");
    }
    if note.as_ref().is_some_and(|n| n.len() > MAX_NOTE_LEN) {
        return error(400, "note is too long");
    }
    mutate(store, |store| {
        if let Some(name) = &name {
            store
                .conn
                .execute(
                    "UPDATE apiKeys SET name = ?1, updatedAt = ?2 WHERE id = ?3",
                    rusqlite::params![name, now, id],
                )
                .map_err(|e| e.to_string())?;
        }
        if let Some(note) = &note {
            store
                .conn
                .execute(
                    "UPDATE apiKeys SET note = ?1, updatedAt = ?2 WHERE id = ?3",
                    rusqlite::params![note, now, id],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(ok(json!({
            "status": "ok", "id": id, "planId": "",
            "limits": {
                "rpm": 0, "tpm": 0, "concurrency": 0, "rph": 0, "rpd": 0,
                "tokenQuota": 0, "queueTimeoutMs": 0, "contextLimit": 0,
            },
        })))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> (PathBuf, KeyStore) {
        let dir =
            std::env::temp_dir().join(format!("9router-keys-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = KeyStore::open(&dir).unwrap();
        (dir, store)
    }

    #[allow(clippy::unnecessary_wraps)] // mint seam shape
    fn fixed_mint() -> std::io::Result<(String, String)> {
        Ok((
            "11111111-2222-4333-8444-555555555555".to_string(),
            format!("sk-{}", "ab".repeat(32)),
        ))
    }

    #[test]
    fn mask_matches_go() {
        assert_eq!(mask_secret("short"), "***");
        assert_eq!(mask_secret("sk-123456789"), "***");
        let secret = format!("sk-{}", "ab".repeat(32));
        let masked = mask_secret(&secret);
        assert_eq!(masked.chars().count(), secret.chars().count());
        assert!(masked.starts_with("sk-a"));
        assert!(masked.ends_with("abab"));
    }

    #[test]
    fn rfc3339_known_instants() {
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(1_767_225_600_000), "2026-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(951_782_400_000), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn create_list_rotate_revoke_cycle() {
        let (dir, mut store) = temp_store("cycle");
        let now = "2026-12-23T00:00:00Z";
        let created = apply_op(
            &mut store,
            "create",
            "",
            r#"{"name":"  Prod  "}"#,
            now,
            &fixed_mint,
        );
        assert_eq!(created.status, 200);
        let secret = created.body["key"].as_str().unwrap().to_string();
        let id = created.body["id"].as_str().unwrap().to_string();
        assert_eq!(
            store.lookup_active(&secret, now).as_deref(),
            Some(id.as_str())
        );

        let list = apply_op(&mut store, "list", "", "", now, &fixed_mint);
        let row = &list.body[0];
        assert_eq!(row["key"], "");
        assert_eq!(row["name"], "Prod");
        assert_eq!(row["isActive"], 1);
        assert!(!list.body.to_string().contains(&secret));

        // Toggle off: lookup dies immediately; toggle on revives.
        let off = apply_op(&mut store, "toggle", &id, "", now, &fixed_mint);
        assert_eq!(off.body["isActive"], false);
        assert_eq!(store.lookup_active(&secret, now), None);
        apply_op(
            &mut store,
            "toggle",
            &id,
            r#"{"isActive":true}"#,
            now,
            &fixed_mint,
        );
        assert!(store.lookup_active(&secret, now).is_some());

        // Rotate: old secret dead next lookup, new one live.
        let rotated = apply_op(&mut store, "rotate", &id, "", now, &|| {
            Ok((id.clone(), format!("sk-{}", "cd".repeat(32))))
        });
        let new_secret = rotated.body["key"].as_str().unwrap().to_string();
        assert_eq!(store.lookup_active(&secret, now), None);
        assert_eq!(
            store.lookup_active(&new_secret, now).as_deref(),
            Some(id.as_str())
        );

        // Bulk delete partial failure shape.
        let bulk = apply_op(
            &mut store,
            "bulk_delete",
            "",
            &format!(r#"{{"ids":["{id}","missing"]}}"#),
            now,
            &fixed_mint,
        );
        assert_eq!(bulk.body["deleted"], json!([id]));
        assert_eq!(bulk.body["failed"][0]["error"], "Key not found");
        assert_eq!(store.lookup_active(&new_secret, now), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validation_and_governance_gap() {
        let (dir, mut store) = temp_store("valid");
        let now = "2026-12-23T00:00:00Z";
        let bad = apply_op(&mut store, "create", "", "{nope", now, &fixed_mint);
        assert_eq!(bad.status, 400);
        let supplied = apply_op(
            &mut store,
            "create",
            "",
            r#"{"name":"x","key":"sk-caller"}"#,
            now,
            &fixed_mint,
        );
        assert_eq!(supplied.status, 400);
        let quota = apply_op(
            &mut store,
            "create",
            "",
            r#"{"name":"x","tokenQuota":100}"#,
            now,
            &fixed_mint,
        );
        assert_eq!(quota.status, 501);
        let negative = apply_op(
            &mut store,
            "create",
            "",
            r#"{"name":"x","tokenQuota":-1}"#,
            now,
            &fixed_mint,
        );
        assert_eq!(negative.status, 400);
        assert_eq!(
            negative.body["error"]["message"],
            "tokenQuota: must be zero (unlimited) or a positive count"
        );
        // Nothing was created by the refused writes.
        assert_eq!(store.counts().unwrap(), (0, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guard_loopback_only_pre_login() {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
        let lo4 = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let lo8 = Some(IpAddr::V4(Ipv4Addr::new(127, 5, 6, 7)));
        let lo6 = Some(IpAddr::V6(Ipv6Addr::LOCALHOST));
        let mapped = Some("::ffff:127.0.0.1".parse().unwrap());
        let lan = Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9)));
        let host = Some("127.0.0.1:20128");
        // Allowed: loopback peer + loopback Host, no origin
        // headers (curl probe), same-origin dashboard fetch.
        assert!(guard(lo4, host, None, None, None).is_ok());
        assert!(guard(lo8, Some("localhost:20128"), None, None, None).is_ok());
        assert!(guard(lo6, Some("[::1]:20128"), None, None, None).is_ok());
        assert!(guard(mapped, host, None, None, None).is_ok());
        assert!(
            guard(
                lo4,
                host,
                Some("http://127.0.0.1:20128"),
                Some("http://127.0.0.1:20128/dashboard"),
                Some("same-origin"),
            )
            .is_ok()
        );
        assert!(guard(lo4, host, None, None, Some("none")).is_ok());
        // Refused: non-loopback / unknown peer (GET list too —
        // the guard is method-agnostic at the edge).
        for peer in [lan, None] {
            let err = guard(peer, host, None, None, None).unwrap_err();
            assert_eq!(err.status, 403);
            assert_eq!(err.body["error"]["type"], "permission_error");
        }
        // Refused: DNS-rebinding Host, missing Host, userinfo.
        for bad in [
            Some("evil.example:20128"),
            Some("127.0.0.1.evil.example"),
            Some("user@127.0.0.1:20128"),
            None,
            Some(""),
        ] {
            assert_eq!(guard(lo4, bad, None, None, None).unwrap_err().status, 403);
        }
        // Refused: cross-origin mutation evidence.
        for (origin, referer, site) in [
            (Some("http://evil.example"), None, None),
            (Some("http://127.0.0.1:9999"), None, None),
            (Some("null"), None, None),
            (None, Some("http://evil.example/x"), None),
            (None, None, Some("cross-site")),
            (None, None, Some("same-site")),
        ] {
            assert_eq!(
                guard(lo4, host, origin, referer, site).unwrap_err().status,
                403
            );
        }
    }

    #[test]
    fn backup_burst_coalesces_and_doctor_corrupt_is_loud() {
        let (dir, mut store) = temp_store("coalesce");
        let now = "2026-12-23T00:00:00Z";
        let counter = std::cell::Cell::new(0u8);
        let mint = || {
            let n = counter.get() + 1;
            counter.set(n);
            Ok((
                format!("11111111-2222-4333-8444-55555555555{n}"),
                format!("sk-{}", format!("{n:02x}").repeat(32)),
            ))
        };
        for name in ["a", "b", "c", "d"] {
            let out = apply_op(
                &mut store,
                "create",
                "",
                &format!(r#"{{"name":"{name}"}}"#),
                now,
                &mint,
            );
            assert_eq!(out.status, 200);
        }
        // 4 rapid mutations, one snapshot: retention was not
        // rotated away by the burst.
        assert!(dir.join("keys.sqlite3.bak.1").exists());
        assert!(!dir.join("keys.sqlite3.bak.2").exists());
        assert_eq!(store.counts().unwrap(), (4, 4));
        drop(store);
        // Corrupt DB: doctor must say ERROR, never "none".
        std::fs::write(KeyStore::db_path(&dir), b"not a database").unwrap();
        let line = doctor_line(&dir);
        assert!(line.contains("ERROR"), "doctor line: {line}");
        assert!(!line.contains("none"), "doctor line: {line}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn db_file_is_0600_and_persists() {
        let (dir, mut store) = temp_store("persist");
        let now = "2026-12-23T00:00:00Z";
        apply_op(
            &mut store,
            "create",
            "",
            r#"{"name":"a"}"#,
            now,
            &fixed_mint,
        );
        drop(store);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(KeyStore::db_path(&dir))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
            let bak_mode = std::fs::metadata(dir.join("keys.sqlite3.bak.1"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(bak_mode, 0o600);
        }
        let reopened = KeyStore::open(&dir).unwrap();
        assert_eq!(reopened.counts().unwrap(), (1, 1));
        assert!(doctor_line(&dir).contains("1 stored, 1 active"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
