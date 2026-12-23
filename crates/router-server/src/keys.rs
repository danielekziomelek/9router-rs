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
//! - Enforcement (1a-ii, this file's auth section): stored
//!   count > 0 enforces on every engine lane with no loopback
//!   exemption; zero stored keys = auth off (fresh installs and
//!   delete-last-key both reopen, never a lockout). A toggled-off
//!   key still counts as stored, so enforcement stays and that
//!   key answers inactive. Every lookup reads the DB (no auth
//!   cache), so toggle/rotate/delete revoke on the next request.
//!   An absent keys DB is the fresh-install state (open creates
//!   it empty = auth off); a present-but-corrupt or
//!   present-but-unreadable DB fails closed (503 on `/v1/*`),
//!   never open. Dashboard session + bind revisit landed in 1a-iii (`auth`).
//! - Reachability (Pax round-2 blocker): every `/api/keys*`
//!   route passes [`guard`] at the HTTP edge: peer must
//!   be loopback (unknown peer fails closed), `Host` must be a
//!   loopback/localhost authority (DNS-rebinding), and
//!   `Origin`/`Referer`/`Sec-Fetch-Site`, when present, must be
//!   same-origin (browser-to-loopback CSRF). Headerless loopback
//!   callers (curl device probe) still work. Since 1a-iii a
//!   valid dashboard session + same-origin evidence is the
//!   alternative path (LAN dashboard); the peer check itself
//!   was augmented, not silently dropped.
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

/// Pax round-2 warnings: the two state transitions that
/// silently change who can call `/v1` must say so in the API
/// response and the audit log (doctor mirrors the second).
/// The vendored dashboard ignores the `warning` field today;
/// surfacing it there is still owed (1a-iii kept the API + doctor + audit).
pub const WARN_AUTH_REOPENED: &str =
    "last key deleted: client-key auth is now OFF, /v1 is open without a key";
pub const WARN_NO_ACTIVE_KEY: &str = "no active key remains: enforcement stays on and /v1 will 401 until a key is toggled on or created";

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
    /// Coalesced `usedCount`/`lastUsedAt` deltas (Go
    /// `RecordApiKeyUsage`, 5s flush interval): id ->
    /// (pending count, last-used RFC3339, last flush ms).
    /// Flushed by direct UPDATE — never through the credential
    /// backup path — and before list/toggle/rotate/delete reads
    /// so the dashboard never shows a stale count for a key it
    /// is about to change. A crash loses at most one interval
    /// of counts (Go's stated tradeoff).
    pending_usage: std::collections::HashMap<String, (i64, String, i64)>,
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
        if path.exists() {
            // Present but owner-unreadable/unwritable is a
            // corrupt-state signal, not a permission to repair:
            // silently chmod-ing it back would mask tampering
            // and turn a fail-closed state into an open one.
            // (A merely loose mode, e.g. 0644, is tightened
            // below as before.)
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(&path)
                    .map_err(|e| e.to_string())?
                    .permissions()
                    .mode();
                if mode & 0o600 != 0o600 {
                    return Err(format!(
                        "keys database {} is present but not owner-readable/writable (mode {:o})",
                        path.display(),
                        mode & 0o777
                    ));
                }
            }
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
        Ok(Self {
            conn,
            path,
            pending_usage: std::collections::HashMap::new(),
        })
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
        Ok((total, 0)) => format!(
            "keys: {total} stored, 0 active (WARNING enforcement on but no active key: \
             /v1 will 401 until a key is toggled on or created)"
        ),
        Ok((total, active)) => {
            format!("keys: {total} stored, {active} active (enforcement on: /v1 requires a key)")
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

/// Loopback guard for `/api/keys*` (Pax round-2 blocker;
/// 1a-iii augments it with the session alternative at the
/// edge, this peer check itself stays). Pure: the actix
/// edge passes peer + headers.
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
            &format!("keys API requires a loopback peer or a dashboard session: {why}"),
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

pub fn is_loopback(ip: IpAddr) -> bool {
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

pub fn host_is_loopback(host: &str) -> bool {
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
pub fn origin_matches_host(value: &str, host: &str) -> bool {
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
    // Land coalesced usage counts before any read or row
    // change (Go flushes on toggle/delete; list/rotate too so
    // the dashboard count is never stale). Direct UPDATE, no
    // credential backup.
    store.flush_pending_usage();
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
                let removed = store
                    .conn
                    .execute("DELETE FROM apiKeys WHERE id = ?1", [id])
                    .map_err(|e| e.to_string())?;
                let mut body = json!({"status": "ok", "success": true, "id": id});
                if removed > 0 && store.counts().is_ok_and(|(total, _)| total == 0) {
                    tracing::warn!(stored = 0, "last client key deleted, auth reopened");
                    body["warning"] = json!(WARN_AUTH_REOPENED);
                }
                Ok(ok(body))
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
        let mut body = json!({"deleted": deleted, "failed": failed});
        if !deleted.is_empty() && store.counts().is_ok_and(|(total, _)| total == 0) {
            tracing::warn!(stored = 0, "last client key deleted, auth reopened");
            body["warning"] = json!(WARN_AUTH_REOPENED);
        }
        Ok(ok(body))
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
        let changed = store
            .conn
            .execute(
                "UPDATE apiKeys SET isActive = ?1, updatedAt = ?2 WHERE id = ?3",
                rusqlite::params![i64::from(new_status), now, id],
            )
            .map_err(|e| e.to_string())?;
        let mut body = json!({
            "status": "ok", "success": true, "id": id, "isActive": new_status,
        });
        if changed > 0
            && !new_status
            && store
                .counts()
                .is_ok_and(|(total, active)| total > 0 && active == 0)
        {
            tracing::warn!(active = 0, "last active client key toggled off");
            body["warning"] = json!(WARN_NO_ACTIVE_KEY);
        }
        Ok(ok(body))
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

// ---------- 1a-ii enforcement ----------

/// Go `RequireApiKey` messages, verbatim. Unknown, rotated,
/// revoked and deleted secrets are indistinguishable
/// ("Invalid API key."); only a known-but-inactive or
/// known-but-expired row says more, exactly as Go does.
pub const MSG_MISSING: &str = "Authentication required. Provide an API key via Authorization: Bearer <key> header or ?key=<key> query parameter.";
pub const MSG_INVALID: &str = "Invalid API key.";
pub const MSG_INACTIVE: &str = "Invalid or inactive API key.";
pub const MSG_EXPIRED: &str = "API key expired.";
pub const MSG_STORE_DOWN: &str =
    "keys store unavailable; authentication is fail-closed until it is repaired";
pub const MSG_BACKOFF: &str = "Too many failed authentication attempts. Retry later.";

/// Failed-auth backoff bounds (new hardening; Go has none):
/// 10 failures from one IP inside a sliding 60s window and
/// further *failed* attempts from that IP answer 429 +
/// `Retry-After` until the oldest failure leaves the window.
/// A correct key from the same IP always works and clears the
/// window, so this cannot lock a legitimate holder out (no
/// lockout `DoS`). Memory is bounded: at most 1024 IPs tracked,
/// expired windows pruned first, then oldest-seen evicted.
pub const BACKOFF_THRESHOLD: usize = 10;
pub const BACKOFF_WINDOW_MS: i64 = 60_000;
pub const BACKOFF_MAX_IPS: usize = 1024;
/// Go `apiKeyUsageFlushInterval`.
const USAGE_FLUSH_MS: i64 = 5_000;

/// The authenticated key's identity snapshot for activity
/// attribution (id + name/display at serve time, so deleted
/// keys keep a labeled history bucket).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthIdentity {
    pub id: String,
    pub name: String,
    pub display: String,
}

/// One enforcement verdict. `Off` = zero stored keys (auth
/// off, presented secret ignored, local-no-key bucket).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthVerdict {
    Off,
    Allowed(AuthIdentity),
    Missing,
    Invalid,
    Inactive,
    Expired,
    /// Keys DB unreadable/corrupt mid-flight: fail closed.
    StoreDown,
}

impl AuthVerdict {
    /// Go message for a refusal verdict (`None` when allowed).
    #[must_use]
    pub fn refusal_message(&self) -> Option<&'static str> {
        match self {
            Self::Off | Self::Allowed(_) => None,
            Self::Missing => Some(MSG_MISSING),
            Self::Invalid => Some(MSG_INVALID),
            Self::Inactive => Some(MSG_INACTIVE),
            Self::Expired => Some(MSG_EXPIRED),
            Self::StoreDown => Some(MSG_STORE_DOWN),
        }
    }
}

/// Go `ExtractApiKey`, with the stream rule adapted to this
/// router's routes: Go accepts `?key=`/`?apiKey=` only when
/// the path ends in `/stream`, but no enforced Rust lane has
/// such a path (streaming here is the body's `stream: true`),
/// so the caller passes `stream_request` for a streaming
/// chat/messages/responses turn and query keys are accepted
/// only then. Non-stream query keys are ignored (missing),
/// exactly as Go ignores them off `/stream`. `x-goog-api-key`
/// is not a client-key header in Go and is rejected here too
/// (JS-only surface; ledgered divergence from JS, parity with
/// Go). Header precedence and the empty-Bearer no-fallthrough
/// are Go's.
#[must_use]
pub fn extract_presented(
    authorization: Option<&str>,
    x_api_key: Option<&str>,
    query: Option<&str>,
    stream_request: bool,
) -> Option<String> {
    if let Some(auth) = authorization.filter(|v| !v.is_empty())
        && let Some((scheme, token)) = auth.split_once(' ')
        && scheme.eq_ignore_ascii_case("bearer")
    {
        let token = token.trim();
        // Go returns the empty string here without falling
        // through to X-API-Key.
        return (!token.is_empty()).then(|| token.to_string());
    }
    if let Some(key) = x_api_key.filter(|v| !v.is_empty()) {
        return Some(key.to_string());
    }
    if stream_request {
        for name in ["key", "apiKey"] {
            if let Some(value) = query_param(query, name).filter(|v| !v.is_empty()) {
                return Some(value);
            }
        }
    }
    None
}

/// One query parameter, percent-decoded (`+` is literal in a
/// key, not a space: Go `url.Values` decodes `+` to space,
/// but a minted secret is `sk-` + hex and never carries
/// either; decoding `%XX` covers hand-built URLs).
fn query_param(query: Option<&str>, name: &str) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key == name {
            return Some(percent_decode(value));
        }
    }
    None
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(u8::try_from(hi * 16 + lo).unwrap_or(b'%'));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// RFC3339 to epoch ms; `None` when unparseable (Go
/// `isApiKeyExpired` fails closed on a corrupt expiry).
fn rfc3339_ms(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<i64> { value.get(range)?.parse().ok() };
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = &value[19..];
    let mut millis = 0_i64;
    if let Some(frac) = rest.strip_prefix('.') {
        let digits: String = frac.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return None;
        }
        millis = format!("{digits:0<3}").get(..3)?.parse().ok()?;
        rest = &frac[digits.len()..];
    }
    let offset_ms = if rest == "Z" || rest == "z" {
        0
    } else {
        let sign = rest.chars().next().filter(|c| *c == '+' || *c == '-')?;
        let parts: Vec<&str> = rest[1..].split(':').collect();
        if parts.len() != 2 {
            return None;
        }
        let oh: i64 = parts[0].parse().ok()?;
        let om: i64 = parts[1].parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        let total = (oh * 60 + om) * 60_000;
        if sign == '+' { total } else { -total }
    };
    // Days from civil (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000 + millis - offset_ms)
}

impl KeyStore {
    /// Enforcement verdict for one presented secret. Reads the
    /// DB every call; no cache. Stored count > 0 enforces
    /// (inactive rows included); zero stored = [`AuthVerdict::Off`]
    /// regardless of what was presented.
    pub fn authenticate(&mut self, presented: Option<&str>, now_ms: i64) -> AuthVerdict {
        let Ok((total, _)) = self.counts() else {
            return AuthVerdict::StoreDown;
        };
        if total == 0 {
            return AuthVerdict::Off;
        }
        let Some(secret) = presented.filter(|s| !s.is_empty()) else {
            return AuthVerdict::Missing;
        };
        let hash = router_core::sha256::sha256_hex(secret.as_bytes());
        let row = self.conn.query_row(
            "SELECT id, keyHash, keyDisplay, name, isActive, expiresAt \
             FROM apiKeys WHERE keyHash = ?1",
            [&hash],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        );
        let (id, stored, display, name, is_active, expires_at) = match row {
            Ok(row) => row,
            Err(rusqlite::Error::QueryReturnedNoRows) => return AuthVerdict::Invalid,
            Err(_) => return AuthVerdict::StoreDown,
        };
        if !constant_time_eq(stored.as_bytes(), hash.as_bytes()) {
            return AuthVerdict::Invalid;
        }
        if is_active != 1 {
            return AuthVerdict::Inactive;
        }
        if !expires_at.is_empty() {
            match rfc3339_ms(&expires_at) {
                // Go: now.After(expires) — equal is still valid.
                Some(expires_ms) if now_ms > expires_ms => return AuthVerdict::Expired,
                Some(_) => {}
                None => return AuthVerdict::Expired,
            }
        }
        self.record_usage(&id, now_ms);
        AuthVerdict::Allowed(AuthIdentity {
            id,
            name: name.unwrap_or_default(),
            display,
        })
    }

    /// Go `RecordApiKeyUsage`: accumulate in memory, flush one
    /// delta UPDATE at most once per 5s per key, never through
    /// the credential backup. Best-effort: a failed flush only
    /// undercounts, it never fails the served request.
    fn record_usage(&mut self, id: &str, now_ms: i64) {
        let entry = self
            .pending_usage
            .entry(id.to_string())
            .or_insert_with(|| (0, String::new(), now_ms));
        entry.0 += 1;
        entry.1 = rfc3339_utc(now_ms);
        if now_ms - entry.2 >= USAGE_FLUSH_MS {
            let (count, last_used, _) = entry.clone();
            entry.0 = 0;
            entry.2 = now_ms;
            self.flush_usage_delta(id, count, &last_used);
        }
    }

    fn flush_usage_delta(&self, id: &str, count: i64, last_used: &str) {
        if count == 0 {
            return;
        }
        if let Err(error) = self.conn.execute(
            "UPDATE apiKeys SET usedCount = usedCount + ?1, lastUsedAt = ?2 WHERE id = ?3",
            rusqlite::params![count, last_used, id],
        ) {
            // Counts only; never the secret (id is not secret).
            tracing::warn!(%error, "api key usage flush failed");
        }
    }

    /// Persist every pending usage delta now (dashboard reads
    /// and row mutations; direct UPDATE, no backup).
    pub fn flush_pending_usage(&mut self) {
        let pending: Vec<(String, i64, String)> = self
            .pending_usage
            .iter_mut()
            .filter(|(_, (count, _, _))| *count > 0)
            .map(|(id, (count, last_used, _))| {
                let taken = *count;
                *count = 0;
                (id.clone(), taken, last_used.clone())
            })
            .collect();
        for (id, count, last_used) in pending {
            self.flush_usage_delta(&id, count, &last_used);
        }
    }

    /// Live key labels for the usage-by-key view:
    /// `(id, name, display, active)`. Counts/labels only.
    pub fn live_labels(&self) -> Vec<(String, String, String, bool)> {
        self.rows().map_or_else(
            |_| Vec::new(),
            |rows| {
                rows.into_iter()
                    .map(|row| {
                        (
                            row.id,
                            row.name.unwrap_or_default(),
                            row.key_display,
                            row.is_active == 1,
                        )
                    })
                    .collect()
            },
        )
    }
}

/// Per-IP failed-auth backoff (bounds on
/// [`BACKOFF_THRESHOLD`]). Pure over injected time.
#[derive(Debug, Default)]
pub struct AuthBackoff {
    /// ip -> failure timestamps (ms) inside the window,
    /// oldest first.
    failures: std::collections::HashMap<IpAddr, std::collections::VecDeque<i64>>,
}

impl AuthBackoff {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one failed attempt; `Some(retry_after_secs)`
    /// when this failure crosses the threshold and the answer
    /// should be 429 instead of 401. The first
    /// [`BACKOFF_THRESHOLD`] failures in the window still
    /// answer 401; the next failed attempt is the first 429.
    pub fn record_failure(&mut self, ip: IpAddr, now_ms: i64) -> Option<u64> {
        self.prune(now_ms);
        if !self.failures.contains_key(&ip) && self.failures.len() >= BACKOFF_MAX_IPS {
            // Evict the entry whose newest failure is oldest.
            if let Some(victim) = self
                .failures
                .iter()
                .min_by_key(|(_, stamps)| stamps.back().copied().unwrap_or(i64::MIN))
                .map(|(ip, _)| *ip)
            {
                self.failures.remove(&victim);
            }
        }
        let stamps = self.failures.entry(ip).or_default();
        let over = stamps.len() >= BACKOFF_THRESHOLD;
        let retry = stamps.front().map_or(1, |oldest| {
            let wait_ms = oldest + BACKOFF_WINDOW_MS - now_ms;
            u64::try_from((wait_ms + 999) / 1000).unwrap_or(1).max(1)
        });
        stamps.push_back(now_ms);
        over.then_some(retry)
    }

    /// A correct key clears the IP's window (no lockout `DoS`).
    pub fn record_success(&mut self, ip: IpAddr) {
        self.failures.remove(&ip);
    }

    fn prune(&mut self, now_ms: i64) {
        self.failures.retain(|_, stamps| {
            while stamps
                .front()
                .is_some_and(|oldest| now_ms - oldest >= BACKOFF_WINDOW_MS)
            {
                stamps.pop_front();
            }
            !stamps.is_empty()
        });
    }

    /// Tracked IPs (memory-bound fixture).
    #[must_use]
    pub fn tracked(&self) -> usize {
        self.failures.len()
    }
}

/// Recorded-core entry for the rust-anything diff: one
/// enforcement decision over a seeded store, Go middleware
/// envelope out. Input JSON: `{seed:[{id,secret,name,
/// isActive,expiresAt}], authorization, xApiKey, query,
/// stream, nowMs}`. Divergences vs Go are corpus-visible:
/// zero seed answers auth-off 200 (Go middleware alone 401s;
/// the stored-count gate is Jayden's criteria) and a
/// `stream:true` query key is accepted (Go wants a `/stream`
/// path suffix no Rust lane has).
#[doc(hidden)]
pub fn auth_record(input: &str) -> String {
    let Ok(value) = serde_json::from_str::<Value>(input) else {
        return "{\"status\":0}".to_string();
    };
    let dir = std::env::temp_dir().join(format!(
        "9router-auth-record-{}-{}",
        std::process::id(),
        value
            .get("nowMs")
            .and_then(Value::as_i64)
            .unwrap_or_default()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let outcome = (|| -> Option<String> {
        std::fs::create_dir_all(&dir).ok()?;
        let mut store = KeyStore::open(&dir).ok()?;
        for row in value.get("seed")?.as_array()? {
            let secret = row.get("secret")?.as_str()?;
            store
                .conn
                .execute(
                    "INSERT INTO apiKeys (id, keyHash, keyDisplay, name, isActive, \
                     createdAt, expiresAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    rusqlite::params![
                        row.get("id")?.as_str()?,
                        router_core::sha256::sha256_hex(secret.as_bytes()),
                        mask_secret(secret),
                        row.get("name").and_then(Value::as_str),
                        row.get("isActive").and_then(Value::as_i64).unwrap_or(1),
                        "2026-12-01T00:00:00Z",
                        row.get("expiresAt").and_then(Value::as_str).unwrap_or(""),
                    ],
                )
                .ok()?;
        }
        let presented = extract_presented(
            value.get("authorization").and_then(Value::as_str),
            value.get("xApiKey").and_then(Value::as_str),
            value.get("query").and_then(Value::as_str),
            value
                .get("stream")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        );
        let now_ms = value.get("nowMs").and_then(Value::as_i64).unwrap_or(0);
        let verdict = store.authenticate(presented.as_deref(), now_ms);
        // Canonical alphabetical key order (the Go wrapper
        // marshals deterministically; the recording compares
        // the returned string).
        let body = match &verdict {
            AuthVerdict::Off => json!({"body": {"auth": "off", "ok": true}, "status": 200}),
            AuthVerdict::Allowed(identity) => {
                json!({"body": {"id": identity.id, "ok": true}, "status": 200})
            }
            refusal => {
                let status = if *refusal == AuthVerdict::StoreDown {
                    503
                } else {
                    401
                };
                json!({"body": {"error": {
                    "code": if status == 503 { "service_unavailable" } else { "invalid_api_key" },
                    "message": refusal.refusal_message().unwrap_or_default(),
                    "type": if status == 503 { "api_error" } else { "authentication_error" },
                }}, "status": status})
            }
        };
        Some(body.to_string())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    outcome.unwrap_or_else(|| "{\"status\":0}".to_string())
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
    fn auth_state_transition_warnings() {
        let (dir, mut store) = temp_store("warn");
        let now = "2026-12-23T00:00:00Z";
        let mint2 = || {
            Ok((
                "22222222-3333-4444-8555-666666666666".to_string(),
                format!("sk-{}", "ef".repeat(32)),
            ))
        };
        let a = apply_op(&mut store, "create", "", "{}", now, &fixed_mint);
        let id_a = a.body["id"].as_str().unwrap().to_string();
        let b = apply_op(&mut store, "create", "", "{}", now, &mint2);
        let id_b = b.body["id"].as_str().unwrap().to_string();

        // Toggling one of two active keys off: no warning.
        let off_a = apply_op(&mut store, "toggle", &id_a, "", now, &fixed_mint);
        assert!(off_a.body.get("warning").is_none());
        // Toggling the last active key off warns + doctor mirrors.
        let off_b = apply_op(&mut store, "toggle", &id_b, "", now, &fixed_mint);
        assert_eq!(off_b.body["warning"], WARN_NO_ACTIVE_KEY);
        assert!(doctor_line(&dir).contains("WARNING enforcement on but no active key"));
        // Toggling back on: no warning, doctor normal again.
        let on_b = apply_op(
            &mut store,
            "toggle",
            &id_b,
            r#"{"isActive":true}"#,
            now,
            &fixed_mint,
        );
        assert!(on_b.body.get("warning").is_none());
        assert!(doctor_line(&dir).contains("2 stored, 1 active"));

        // Non-last delete: shape unchanged, no warning.
        let del_a = apply_op(&mut store, "delete", &id_a, "", now, &fixed_mint);
        assert!(del_a.body.get("warning").is_none());
        // Bulk-deleting the last key warns auth reopened.
        let bulk = apply_op(
            &mut store,
            "bulk_delete",
            "",
            &format!(r#"{{"ids":["{id_b}"]}}"#),
            now,
            &fixed_mint,
        );
        assert_eq!(bulk.body["warning"], WARN_AUTH_REOPENED);
        assert!(doctor_line(&dir).contains("none (auth off"));

        // Single delete of the last key warns too; deleting a
        // missing id on an empty store does not.
        let c = apply_op(&mut store, "create", "", "{}", now, &fixed_mint);
        let id_c = c.body["id"].as_str().unwrap().to_string();
        let del_c = apply_op(&mut store, "delete", &id_c, "", now, &fixed_mint);
        assert_eq!(del_c.body["warning"], WARN_AUTH_REOPENED);
        let del_missing = apply_op(&mut store, "delete", "missing", "", now, &fixed_mint);
        assert!(del_missing.body.get("warning").is_none());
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
    #[test]
    fn extract_presented_go_matrix() {
        let q = Some("key=sk-query&apiKey=sk-query2");
        // Header precedence: Bearer > X-API-Key > query.
        assert_eq!(
            extract_presented(Some("Bearer sk-a"), Some("sk-b"), q, true).as_deref(),
            Some("sk-a")
        );
        assert_eq!(
            extract_presented(Some("bearer  sk-a "), None, None, false).as_deref(),
            Some("sk-a")
        );
        assert_eq!(
            extract_presented(None, Some("sk-b"), q, true).as_deref(),
            Some("sk-b")
        );
        // Non-Bearer Authorization falls through (Go).
        assert_eq!(
            extract_presented(Some("Basic xyz"), Some("sk-b"), None, false).as_deref(),
            Some("sk-b")
        );
        assert_eq!(
            extract_presented(Some("Bearer"), Some("sk-b"), None, false).as_deref(),
            Some("sk-b")
        );
        // Empty Bearer token does NOT fall through (Go).
        assert_eq!(
            extract_presented(Some("Bearer "), Some("sk-b"), q, true),
            None
        );
        // Query only on stream requests; key before apiKey.
        assert_eq!(extract_presented(None, None, q, false), None);
        assert_eq!(
            extract_presented(None, None, q, true).as_deref(),
            Some("sk-query")
        );
        assert_eq!(
            extract_presented(None, None, Some("apiKey=sk-q2"), true).as_deref(),
            Some("sk-q2")
        );
        assert_eq!(
            extract_presented(None, None, Some("key=sk%2Dx"), true).as_deref(),
            Some("sk-x")
        );
        // x-goog-api-key is never consulted: extract has no
        // parameter for it, so a goog-only request is missing.
        assert_eq!(extract_presented(None, None, None, true), None);
    }

    #[test]
    fn authenticate_verdicts_and_stored_count_gate() {
        let (dir, mut store) = temp_store("authz");
        let now_ms = 1_767_225_600_000; // 2026-01-01T00:00:00Z
        let now = "2026-01-01T00:00:00Z";
        // Zero stored: auth off even with a presented secret.
        assert_eq!(store.authenticate(None, now_ms), AuthVerdict::Off);
        assert_eq!(
            store.authenticate(Some("sk-whatever"), now_ms),
            AuthVerdict::Off
        );

        let created = apply_op(
            &mut store,
            "create",
            "",
            r#"{"name":"Prod"}"#,
            now,
            &fixed_mint,
        );
        let secret = created.body["key"].as_str().unwrap().to_string();
        let id = created.body["id"].as_str().unwrap().to_string();
        assert_eq!(store.authenticate(None, now_ms), AuthVerdict::Missing);
        assert_eq!(store.authenticate(Some(""), now_ms), AuthVerdict::Missing);
        assert_eq!(
            store.authenticate(Some("sk-unknown"), now_ms),
            AuthVerdict::Invalid
        );
        match store.authenticate(Some(&secret), now_ms) {
            AuthVerdict::Allowed(identity) => {
                assert_eq!(identity.id, id);
                assert_eq!(identity.name, "Prod");
                assert!(identity.display.starts_with("sk-a"));
            }
            other => panic!("expected Allowed, got {other:?}"),
        }
        // Toggle off: stored > 0 still enforces, key inactive.
        apply_op(&mut store, "toggle", &id, "", now, &fixed_mint);
        assert_eq!(
            store.authenticate(Some(&secret), now_ms),
            AuthVerdict::Inactive
        );
        assert_eq!(store.authenticate(None, now_ms), AuthVerdict::Missing);
        apply_op(
            &mut store,
            "toggle",
            &id,
            r#"{"isActive":true}"#,
            now,
            &fixed_mint,
        );
        // Expired + unparseable expiry fail closed (Go).
        for expiry in ["2025-12-31T23:59:59Z", "not-a-date", "2026-13-01T00:00:00Z"] {
            store
                .conn
                .execute("UPDATE apiKeys SET expiresAt = ?1", [expiry])
                .unwrap();
            assert_eq!(
                store.authenticate(Some(&secret), now_ms),
                AuthVerdict::Expired,
                "{expiry}"
            );
        }
        // Equal-to-now expiry is still valid (Go After check);
        // offset spelling parses.
        store
            .conn
            .execute(
                "UPDATE apiKeys SET expiresAt = '2026-01-01T07:00:00+07:00'",
                [],
            )
            .unwrap();
        assert!(matches!(
            store.authenticate(Some(&secret), now_ms),
            AuthVerdict::Allowed(_)
        ));
        store
            .conn
            .execute("UPDATE apiKeys SET expiresAt = ''", [])
            .unwrap();
        // Rotate: old secret indistinguishable from unknown.
        apply_op(&mut store, "rotate", &id, now, now, &|| {
            Ok((id.clone(), format!("sk-{}", "cd".repeat(32))))
        });
        assert_eq!(
            store.authenticate(Some(&secret), now_ms),
            AuthVerdict::Invalid
        );
        // Delete last key: auth off again, no lockout.
        apply_op(&mut store, "delete", &id, "", now, &fixed_mint);
        assert_eq!(store.authenticate(None, now_ms), AuthVerdict::Off);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn usage_coalesces_flushes_without_backup() {
        let (dir, mut store) = temp_store("usage");
        let now = "2026-01-01T00:00:00Z";
        let created = apply_op(
            &mut store,
            "create",
            "",
            r#"{"name":"P"}"#,
            now,
            &fixed_mint,
        );
        let secret = created.body["key"].as_str().unwrap().to_string();
        let bak_mtime = std::fs::metadata(dir.join("keys.sqlite3.bak.1"))
            .unwrap()
            .modified()
            .unwrap();
        // Three authentications inside the flush interval:
        // count is pending, row not yet written, no backup.
        for offset in [0, 1000, 2000] {
            assert!(matches!(
                store.authenticate(Some(&secret), 1_767_225_600_000 + offset),
                AuthVerdict::Allowed(_)
            ));
        }
        let row = &store.rows().unwrap()[0];
        assert_eq!(row.used_count, 0);
        // List read flushes (dashboard never stale).
        let list = apply_op(&mut store, "list", "", "", now, &fixed_mint);
        assert_eq!(list.body[0]["usedCount"], 3);
        assert_eq!(list.body[0]["lastUsedAt"], "2026-01-01T00:00:02Z");
        // Usage writes never rotated the credential backup.
        assert_eq!(
            std::fs::metadata(dir.join("keys.sqlite3.bak.1"))
                .unwrap()
                .modified()
                .unwrap(),
            bak_mtime
        );
        assert!(!dir.join("keys.sqlite3.bak.2").exists());
        // Interval flush: a request 5s after the pending
        // window opened writes the delta itself.
        assert!(matches!(
            store.authenticate(Some(&secret), 1_767_225_600_000 + 3000),
            AuthVerdict::Allowed(_)
        ));
        assert!(matches!(
            store.authenticate(Some(&secret), 1_767_225_600_000 + 9000),
            AuthVerdict::Allowed(_)
        ));
        assert_eq!(store.rows().unwrap()[0].used_count, 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backoff_bounds_and_no_lockout() {
        use std::net::{IpAddr, Ipv4Addr};
        let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7));
        let mut backoff = AuthBackoff::new();
        // First 10 failures: 401 territory (None).
        for i in 0..BACKOFF_THRESHOLD {
            assert_eq!(
                backoff.record_failure(ip, i64::try_from(i).unwrap() * 1000),
                None
            );
        }
        // 11th failed attempt: 429 with Retry-After to window end.
        let retry = backoff.record_failure(ip, 10_000).expect("429");
        assert!((50..=60).contains(&retry), "retry {retry}");
        // Correct key clears: next failure is a plain 401 again.
        backoff.record_success(ip);
        assert_eq!(backoff.record_failure(ip, 11_000), None);
        // Window expiry prunes.
        assert_eq!(backoff.record_failure(ip, 11_000 + BACKOFF_WINDOW_MS), None);
        assert_eq!(backoff.tracked(), 1);
        // Memory bound: 2000 distinct IPs, cap holds.
        for n in 0..2000_u32 {
            let addr = IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + n));
            backoff.record_failure(addr, 200_000);
        }
        assert!(
            backoff.tracked() <= BACKOFF_MAX_IPS,
            "{}",
            backoff.tracked()
        );
    }

    #[test]
    fn absent_vs_corrupt_vs_unreadable_db() {
        // Absent: doctor says none (auth off), open creates empty.
        let dir =
            std::env::temp_dir().join(format!("9router-keys-test-absent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(doctor_line(&dir).contains("none"));
        let store = KeyStore::open(&dir).unwrap();
        assert_eq!(store.counts().unwrap(), (0, 0));
        drop(store);
        // Corrupt: open fails (fail-closed upstream), doctor ERROR.
        std::fs::write(KeyStore::db_path(&dir), b"not a database").unwrap();
        assert!(KeyStore::open(&dir).is_err());
        assert!(doctor_line(&dir).contains("ERROR"));
        // Present but owner-unreadable: open fails, not repaired.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir2 = std::env::temp_dir().join(format!(
                "9router-keys-test-unreadable-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir2);
            std::fs::create_dir_all(&dir2).unwrap();
            let store = KeyStore::open(&dir2).unwrap();
            drop(store);
            std::fs::set_permissions(
                KeyStore::db_path(&dir2),
                std::fs::Permissions::from_mode(0o000),
            )
            .unwrap();
            let err = KeyStore::open(&dir2).err().expect("must fail closed");
            assert!(err.contains("not owner-readable"), "{err}");
            assert!(doctor_line(&dir2).contains("ERROR"));
            std::fs::set_permissions(
                KeyStore::db_path(&dir2),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            let _ = std::fs::remove_dir_all(&dir2);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
