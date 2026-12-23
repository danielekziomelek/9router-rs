//! Dashboard login + bind revisit (unit 1a-iii).
//!
//! Ported shapes from 9router-go `internal/handlers/dashboard/
//! auth.go`, `setup.go`, `security.go`, `auth_totp.go` and
//! `internal/middleware/dashboard_auth.go` @ `82f140b` (recorded
//! with rust-anything; counts in `docs/PORTING.md`), with
//! Jayden/Pax-approved divergences:
//!
//! - No default password and no `INITIAL_PASSWORD`: Go's
//!   well-known `123456` fallback is rejected outright. A
//!   password exists only when the operator sets one (setup
//!   wizard, Settings, or never).
//! - Existing installs are never locked out by upgrading:
//!   undecided + existing data (config/keys/activity present at
//!   first boot) means login off, no wizard. Only a genuinely
//!   fresh install (none of those at first boot) is
//!   wizard-eligible, and the wizard is loopback-only.
//! - Passwords are Argon2id (OWASP `m=19456KiB, t=2, p=1`,
//!   PHC string), not Go's bcrypt. The hash lives only in
//!   `<data_dir>/auth.sqlite3`, never in `config.json`;
//!   legacy raw `requireLogin`/`password`/`tokenVersion` in
//!   config are ignored, doctor-warned and stripped on the
//!   next persist.
//! - Sessions are opaque 256-bit tokens, SHA-256 at rest,
//!   server-side revocable (logout / password change /
//!   require-login toggle / CLI reset all revoke immediately),
//!   not Go's JWT + tokenVersion epoch. Cookie `auth_token`,
//!   `HttpOnly; SameSite=Lax; Path=/`, `Max-Age` from
//!   `sessionTimeout` (15m/1h/24h/7d/never, default 24h),
//!   `Secure` only when `AUTH_COOKIE_SECURE=true` or a
//!   loopback peer asserts `x-forwarded-proto: https` (a
//!   forwarded header from a LAN peer is never trusted).
//! - A client API key never grants dashboard access and a
//!   dashboard session never grants `/v1` (Go's normal group
//!   admits client keys; decolua/9router JS sides with us).
//! - Failed-login backoff verifies first: the correct
//!   password always succeeds and clears the window (Go
//!   429s before verifying). Five failures in 60s per peer
//!   IP, then failed attempts answer 429 + `Retry-After`.
//!   Verification is semaphore-bounded (2 concurrent);
//!   excess attempts answer 429 without verifying.
//! - Forgotten password: local CLI only
//!   (`9router-rs auth reset-password`, local file access).
//!   There is no remote reset endpoint (404).
//! - Bind revisit: non-loopback binds only when requireLogin
//!   is on, a password is set and at least one active client
//!   key exists; otherwise refused naming each missing
//!   piece. No escape hatch. Hostnames are rejected (IP
//!   literals only). Plain HTTP on a LAN is sniffable; the
//!   start log and doctor say so and recommend a tunnel or
//!   TLS reverse proxy. No TLS is claimed.
//! - TOTP / SSO / CLI-token are named 501 gaps, auth-gated
//!   where Go always-protects them.
//!
//! Storage mirrors the keys store: separate
//! `<data_dir>/auth.sqlite3` (0600 pre-created, WAL,
//! `synchronous=FULL`, sidecars 0600), numbered 0600
//! `VACUUM INTO` backups (retention 3, 60s coalescing)
//! before credential mutations. A present-but-corrupt or
//! unreadable DB fails closed: dashboard + login answer
//! 503, `/health` stays 200, `/v1` is untouched. Audit rows
//! and logs carry counts/events only, never a password,
//! token or hash.

use std::collections::{HashMap, VecDeque};
use std::io::Read as _;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

/// Session cookie name (Go parity).
pub const COOKIE_NAME: &str = "auth_token";
/// Password length bounds: Go setup minimum 8; the cap keeps
/// Argon2 input (and the 4KiB auth bodies) bounded.
pub const MIN_PASSWORD_LEN: usize = 8;
pub const MAX_PASSWORD_LEN: usize = 1024;
/// Auth POST body cap (Go setup `readSetupBody` 4KiB).
pub const MAX_AUTH_BODY: usize = 4096;
/// Live session cap; oldest evicted beyond this.
pub const MAX_SESSIONS: i64 = 64;
/// Failed-login backoff: threshold failures per window/IP.
pub const BACKOFF_THRESHOLD: usize = 5;
pub const BACKOFF_WINDOW_MS: i64 = 60_000;
const BACKOFF_MAX_IPS: usize = 1024;
const BACKUP_RETENTION: usize = 3;
const BACKUP_COALESCE: Duration = Duration::from_secs(60);

pub const RESET_HINT: &str = "Forgot password? Reset it locally: run `9router-rs auth reset-password` on the machine running 9router-rs.";
pub const WARN_REQUIRE_LOGIN_OFF: &str =
    "requireLogin is OFF: anyone who can reach the dashboard can use it without a password";
pub const WARN_SETUP_SKIPPED: &str = "password skipped: the dashboard has no login; set one in Settings > Security before exposing it beyond loopback";
pub const TOTP_GAP: &str = "TOTP second factor is not implemented yet";
pub const SSO_GAP: &str = "SSO (OIDC/SAML) login is not implemented yet; password login only";

/// Setup decision state. `Undecided` is the pre-1a-iii
/// upgrade state (and the fresh-install wizard state);
/// `fresh` on the snapshot separates the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupState {
    Undecided,
    Off,
    On,
}

impl SetupState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Undecided => "undecided",
            Self::Off => "off",
            Self::On => "on",
        }
    }
    fn parse(text: &str) -> Self {
        match text {
            "off" => Self::Off,
            "on" => Self::On,
            _ => Self::Undecided,
        }
    }
}

/// One read of the auth singleton.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthSnapshot {
    pub state: SetupState,
    /// No config/keys/activity existed at first boot.
    pub fresh: bool,
    pub has_password: bool,
}

impl AuthSnapshot {
    /// What status/require-login report: on, or fresh and
    /// undecided (the SPA then bounces to the wizard).
    #[must_use]
    pub fn require_login(self) -> bool {
        self.state == SetupState::On || (self.state == SetupState::Undecided && self.fresh)
    }
    /// The gate demands a session only once login is on.
    /// Undecided (fresh or existing) stays open: the bind is
    /// loopback-only in that state, so exposure is local,
    /// exactly as before 1a-iii — no upgrade lockout, and
    /// the fresh wizard is reached via the SPA bounce.
    #[must_use]
    pub fn gate_requires_session(self) -> bool {
        self.state == SetupState::On
    }
    /// Dashboard-accessible without a session cookie.
    #[must_use]
    pub fn open_access(self) -> bool {
        self.state == SetupState::Off || (self.state == SetupState::Undecided && !self.fresh)
    }
}

/// Fresh-install test, evaluated before the server creates
/// keys/activity state: none of config, keys DB or activity
/// data may exist.
#[must_use]
pub fn fresh_install(data_dir: &Path) -> bool {
    if data_dir.join("config.json").exists() || data_dir.join("keys.sqlite3").exists() {
        return false;
    }
    let activity = data_dir.join("activity");
    if activity.join("activity.sqlite3").exists() {
        return false;
    }
    match std::fs::read_dir(&activity) {
        Ok(entries) => !entries
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with("events-")),
        Err(_) => true,
    }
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

/// The auth store: one SQLite connection under the caller's
/// mutex (keys/activity pattern). Reads hit the DB every
/// request, so the CLI reset and revocations apply to a
/// running server on the next request.
pub struct AuthStore {
    conn: rusqlite::Connection,
    path: PathBuf,
}

impl AuthStore {
    #[must_use]
    pub fn db_path(data_dir: &Path) -> PathBuf {
        data_dir.join("auth.sqlite3")
    }

    /// Open (creating 0600 first) and apply the additive
    /// schema; seed the undecided singleton on first open.
    /// `fresh_hint` is the caller's pre-creation
    /// [`fresh_install`] reading (the server computes it
    /// before opening keys/activity); `None` computes it
    /// here (CLI paths, where existing data is already
    /// on disk and reads as existing).
    pub fn open(data_dir: &Path, fresh_hint: Option<bool>) -> Result<Self, String> {
        let path = Self::db_path(data_dir);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        if path.exists() {
            // Present but owner-unreadable/unwritable is a
            // corrupt-state signal, not a permission to
            // repair (keys pattern).
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(&path)
                    .map_err(|e| e.to_string())?
                    .permissions()
                    .mode();
                if mode & 0o600 != 0o600 {
                    return Err(format!(
                        "auth database {} is present but not owner-readable/writable (mode {:o})",
                        path.display(),
                        mode & 0o777
                    ));
                }
            }
        } else {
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
             CREATE TABLE IF NOT EXISTS dashboard_auth (\
               id INTEGER PRIMARY KEY CHECK (id = 1), \
               setup_state TEXT NOT NULL DEFAULT 'undecided', \
               fresh INTEGER NOT NULL DEFAULT 0, \
               password_hash TEXT, \
               updated_ms INTEGER NOT NULL DEFAULT 0); \
             CREATE TABLE IF NOT EXISTS sessions (\
               token_hash TEXT PRIMARY KEY, \
               created_ms INTEGER NOT NULL, \
               expires_ms INTEGER, \
               last_seen_ms INTEGER NOT NULL, \
               revoked INTEGER NOT NULL DEFAULT 0); \
             CREATE TABLE IF NOT EXISTS auth_audit (\
               id INTEGER PRIMARY KEY AUTOINCREMENT, \
               ts_ms INTEGER NOT NULL, \
               event TEXT NOT NULL, \
               detail TEXT NOT NULL DEFAULT '');",
        )
        .map_err(|e| e.to_string())?;
        set_0600(&path.with_extension("sqlite3-wal"));
        set_0600(&path.with_extension("sqlite3-shm"));
        let fresh = fresh_hint.unwrap_or_else(|| fresh_install(data_dir));
        conn.execute(
            "INSERT OR IGNORE INTO dashboard_auth (id, setup_state, fresh) \
             VALUES (1, 'undecided', ?1)",
            [i64::from(fresh)],
        )
        .map_err(|e| e.to_string())?;
        Ok(Self { conn, path })
    }

    /// Read-only snapshot for doctor/bind: an absent DB is
    /// the undecided state (fresh computed from data
    /// presence); a present-but-unreadable DB is an error,
    /// never silently undecided.
    pub fn snapshot_at(data_dir: &Path) -> Result<AuthSnapshot, String> {
        let path = Self::db_path(data_dir);
        if !path.exists() {
            return Ok(AuthSnapshot {
                state: SetupState::Undecided,
                fresh: fresh_install(data_dir),
                has_password: false,
            });
        }
        let conn = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(|e| e.to_string())?;
        let _ = conn.execute_batch("PRAGMA busy_timeout=5000;");
        read_snapshot(&conn)
    }

    pub fn snapshot(&self) -> Result<AuthSnapshot, String> {
        read_snapshot(&self.conn)
    }

    pub fn password_hash(&self) -> Result<Option<String>, String> {
        self.conn
            .query_row(
                "SELECT password_hash FROM dashboard_auth WHERE id = 1",
                [],
                |row| row.get::<_, Option<String>>(0),
            )
            .map(|hash| hash.filter(|h| !h.is_empty()))
            .map_err(|e| e.to_string())
    }

    fn backup(&self) -> Result<(), String> {
        let bak = |n: usize| self.path.with_extension(format!("sqlite3.bak.{n}"));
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
            .map_err(|e| format!("auth backup failed: {e}"))?;
        set_0600(&dest);
        Ok(())
    }

    fn audit(&self, now_ms: i64, event: &str, detail: &str) {
        let _ = self.conn.execute(
            "INSERT INTO auth_audit (ts_ms, event, detail) VALUES (?1, ?2, ?3)",
            rusqlite::params![now_ms, event, detail],
        );
        // Counts/events only; never a password/token/hash.
        tracing::info!(event, detail, "dashboard auth audit");
    }

    fn revoke_all_sessions(&self) -> i64 {
        self.conn
            .execute("DELETE FROM sessions", [])
            .map_or(0, |n| i64::try_from(n).unwrap_or(i64::MAX))
    }

    /// Setup decision, single-winner: the conditional update
    /// only lands from `undecided` inside `BEGIN IMMEDIATE`,
    /// so concurrent setup POSTs produce exactly one winner;
    /// losers get `Ok(false)` and no session. Prior sessions
    /// (auto-issued while open) are revoked either way the
    /// winner lands.
    pub fn setup_decide(
        &mut self,
        password_hash: Option<&str>,
        now_ms: i64,
    ) -> Result<bool, String> {
        self.backup()?;
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let state = if password_hash.is_some() {
            SetupState::On
        } else {
            SetupState::Off
        };
        let changed = tx
            .execute(
                "UPDATE dashboard_auth SET setup_state = ?1, password_hash = ?2, \
                 updated_ms = ?3 WHERE id = 1 AND setup_state = 'undecided'",
                rusqlite::params![state.as_str(), password_hash, now_ms],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Ok(false);
        }
        let revoked = tx
            .execute("DELETE FROM sessions", [])
            .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO auth_audit (ts_ms, event, detail) VALUES (?1, ?2, ?3)",
            rusqlite::params![
                now_ms,
                if password_hash.is_some() {
                    "setup-password"
                } else {
                    "setup-skip"
                },
                format!("revoked_sessions={revoked}")
            ],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        tracing::info!(
            event = if password_hash.is_some() {
                "setup-password"
            } else {
                "setup-skip"
            },
            revoked_sessions = revoked,
            "dashboard auth audit"
        );
        Ok(true)
    }

    /// Store a new password hash and revoke every session
    /// (the caller re-issues its own cookie). `require`
    /// decides the login state; `None` keeps it, except a
    /// first-ever set (no prior hash) decides `On` — from
    /// undecided or from a setup skip alike.
    pub fn set_password(
        &mut self,
        password_hash: &str,
        require: Option<bool>,
        now_ms: i64,
    ) -> Result<(), String> {
        self.backup()?;
        let current = self.snapshot()?;
        let state = match require {
            Some(true) => SetupState::On,
            Some(false) => SetupState::Off,
            None if !current.has_password => SetupState::On,
            None => current.state,
        };
        self.conn
            .execute(
                "UPDATE dashboard_auth SET setup_state = ?1, password_hash = ?2, \
                 updated_ms = ?3 WHERE id = 1",
                rusqlite::params![state.as_str(), password_hash, now_ms],
            )
            .map_err(|e| e.to_string())?;
        let revoked = self.revoke_all_sessions();
        self.audit(
            now_ms,
            "password-change",
            &format!("state={} revoked_sessions={revoked}", state.as_str()),
        );
        Ok(())
    }

    /// Require-login toggle. Both directions revoke every
    /// session: turning off must not leave a cookie that
    /// silently re-authenticates later, and turning on must
    /// kill auto-issued open-access sessions (the caller
    /// gets a fresh cookie from the handler).
    pub fn set_require_login(&mut self, on: bool, now_ms: i64) -> Result<(), String> {
        self.backup()?;
        let state = if on { SetupState::On } else { SetupState::Off };
        self.conn
            .execute(
                "UPDATE dashboard_auth SET setup_state = ?1, updated_ms = ?2 WHERE id = 1",
                rusqlite::params![state.as_str(), now_ms],
            )
            .map_err(|e| e.to_string())?;
        let revoked = self.revoke_all_sessions();
        self.audit(
            now_ms,
            if on {
                "require-login-on"
            } else {
                "require-login-off"
            },
            &format!("revoked_sessions={revoked}"),
        );
        Ok(())
    }

    /// CLI reset: clear the hash, decide login off, revoke
    /// every session. Returns revoked count.
    pub fn reset_password(&mut self, now_ms: i64) -> Result<i64, String> {
        self.backup()?;
        self.conn
            .execute(
                "UPDATE dashboard_auth SET setup_state = 'off', password_hash = NULL, \
                 updated_ms = ?1 WHERE id = 1",
                [now_ms],
            )
            .map_err(|e| e.to_string())?;
        let revoked = self.revoke_all_sessions();
        self.audit(
            now_ms,
            "cli-reset-password",
            &format!("revoked_sessions={revoked}"),
        );
        Ok(revoked)
    }

    /// Mint a session; returns the bearer token (only its
    /// SHA-256 is stored). Expired rows prune first; beyond
    /// [`MAX_SESSIONS`] the oldest are evicted.
    pub fn create_session(&mut self, now_ms: i64, ttl_ms: Option<i64>) -> Result<String, String> {
        let token = hex(&random_bytes::<32>().map_err(|e| e.to_string())?);
        let hash = router_core::sha256::sha256_hex(token.as_bytes());
        let _ = self.conn.execute(
            "DELETE FROM sessions WHERE revoked != 0 OR \
             (expires_ms IS NOT NULL AND expires_ms <= ?1)",
            [now_ms],
        );
        self.conn
            .execute(
                "INSERT INTO sessions (token_hash, created_ms, expires_ms, last_seen_ms) \
                 VALUES (?1, ?2, ?3, ?2)",
                rusqlite::params![hash, now_ms, ttl_ms.map(|ttl| now_ms + ttl)],
            )
            .map_err(|e| e.to_string())?;
        let _ = self.conn.execute(
            "DELETE FROM sessions WHERE token_hash IN \
             (SELECT token_hash FROM sessions ORDER BY created_ms DESC, rowid DESC \
              LIMIT -1 OFFSET ?1)",
            [MAX_SESSIONS],
        );
        Ok(token)
    }

    /// Per-request session check against the DB (revocation
    /// is immediate; no cache). `last_seen` writes at most
    /// once a minute per session.
    pub fn session_valid(&self, token: &str, now_ms: i64) -> bool {
        if token.is_empty() || token.len() > 128 {
            return false;
        }
        let hash = router_core::sha256::sha256_hex(token.as_bytes());
        let row = self.conn.query_row(
            "SELECT expires_ms, last_seen_ms, revoked FROM sessions WHERE token_hash = ?1",
            [&hash],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        );
        let Ok((expires, last_seen, revoked)) = row else {
            return false;
        };
        if revoked != 0 || expires.is_some_and(|expires| expires <= now_ms) {
            let _ = self
                .conn
                .execute("DELETE FROM sessions WHERE token_hash = ?1", [&hash]);
            return false;
        }
        if now_ms - last_seen >= 60_000 {
            let _ = self.conn.execute(
                "UPDATE sessions SET last_seen_ms = ?1 WHERE token_hash = ?2",
                rusqlite::params![now_ms, hash],
            );
        }
        true
    }

    pub fn delete_session(&self, token: &str) -> bool {
        let hash = router_core::sha256::sha256_hex(token.as_bytes());
        self.conn
            .execute("DELETE FROM sessions WHERE token_hash = ?1", [&hash])
            .is_ok_and(|n| n > 0)
    }

    pub fn session_count(&self, now_ms: i64) -> i64 {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE revoked = 0 AND \
                 (expires_ms IS NULL OR expires_ms > ?1)",
                [now_ms],
                |row| row.get(0),
            )
            .unwrap_or(0)
    }
}

fn read_snapshot(conn: &rusqlite::Connection) -> Result<AuthSnapshot, String> {
    conn.query_row(
        "SELECT setup_state, fresh, password_hash FROM dashboard_auth WHERE id = 1",
        [],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        },
    )
    .map(|(state, fresh, hash)| AuthSnapshot {
        state: SetupState::parse(&state),
        fresh: fresh != 0,
        has_password: hash.is_some_and(|h| !h.is_empty()),
    })
    .map_err(|e| e.to_string())
}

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

// ---------- password hashing (Argon2id, OWASP params) ----------

fn argon2() -> argon2::Argon2<'static> {
    // OWASP cheat-sheet first choice: m=19MiB, t=2, p=1.
    let params =
        argon2::Params::new(19_456, 2, 1, Some(32)).expect("OWASP params are valid Argon2 params");
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
}

/// Hash a password to a PHC string. CPU/memory heavy:
/// callers run it on a blocking thread under the verify
/// semaphore.
pub fn hash_password(password: &str) -> Result<String, String> {
    use argon2::PasswordHasher as _;
    argon2()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|e| e.to_string())
}

/// Verify against a stored PHC string (params ride in the
/// string, so future param bumps keep old hashes valid).
#[must_use]
pub fn verify_password(password: &str, phc: &str) -> bool {
    use argon2::PasswordVerifier as _;
    let Ok(parsed) = argon2::password_hash::phc::PasswordHash::new(phc) else {
        return false;
    };
    argon2()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Timing equalizer for the no-hash path: verify against a
/// dummy hash minted once with the same params, so login
/// latency does not reveal whether a password is set.
pub fn verify_dummy(password: &str) {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let dummy =
        DUMMY.get_or_init(|| hash_password("dummy-password-for-timing-only").unwrap_or_default());
    let _ = verify_password(password, dummy);
}

/// Password shape validation shared by setup/change/login
/// rotation. Returns the Go-shaped message.
pub fn validate_new_password(password: &str) -> Result<(), String> {
    if password.is_empty() {
        return Err("newPassword is required".to_string());
    }
    if password.len() < MIN_PASSWORD_LEN {
        return Err("Password must be at least 8 characters".to_string());
    }
    if password.len() > MAX_PASSWORD_LEN {
        return Err("Password is too long".to_string());
    }
    Ok(())
}

// ---------- failed-login backoff ----------

#[derive(Debug, Default)]
struct BackoffEntry {
    fails: VecDeque<i64>,
    lock_level: u32,
}

/// Per-peer-IP failed-login backoff. Pure over injected
/// time; the peer is the socket IP only (never
/// `x-forwarded-for`). Bounded: at most
/// [`BACKOFF_MAX_IPS`] tracked, oldest evicted.
#[derive(Debug, Default)]
pub struct LoginBackoff {
    entries: HashMap<IpAddr, BackoffEntry>,
}

/// One failed attempt's answer shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailOutcome {
    /// Attempts left before lockout (401 shape).
    pub remaining: usize,
    /// `Some(secs)` when this failure answers 429.
    pub retry_after: Option<u64>,
}

impl LoginBackoff {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn prune(&mut self, now_ms: i64) {
        self.entries.retain(|_, entry| {
            while entry
                .fails
                .front()
                .is_some_and(|oldest| now_ms - oldest >= BACKOFF_WINDOW_MS)
            {
                entry.fails.pop_front();
            }
            !entry.fails.is_empty()
        });
    }

    /// Record one failed verify. The first
    /// [`BACKOFF_THRESHOLD`] failures in the window answer
    /// 401 with `remaining` counting down; further failed
    /// attempts answer 429. Verification already happened
    /// (correct passwords never reach here), so there is
    /// no lockout denial-of-service.
    pub fn record_failure(&mut self, ip: IpAddr, now_ms: i64) -> FailOutcome {
        self.prune(now_ms);
        if !self.entries.contains_key(&ip)
            && self.entries.len() >= BACKOFF_MAX_IPS
            && let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.fails.back().copied().unwrap_or(i64::MIN))
                .map(|(ip, _)| *ip)
        {
            self.entries.remove(&victim);
        }
        let entry = self.entries.entry(ip).or_default();
        let over = entry.fails.len() >= BACKOFF_THRESHOLD;
        let retry = entry.fails.front().map_or(1, |oldest| {
            let wait_ms = oldest + BACKOFF_WINDOW_MS - now_ms;
            u64::try_from((wait_ms + 999) / 1000).unwrap_or(1).max(1)
        });
        entry.fails.push_back(now_ms);
        while entry.fails.len() > 64 {
            entry.fails.pop_front();
        }
        if entry.fails.len() >= BACKOFF_THRESHOLD {
            entry.lock_level = entry.lock_level.max(1);
        }
        if over {
            entry.lock_level += 1;
            FailOutcome {
                remaining: 0,
                retry_after: Some(retry),
            }
        } else {
            FailOutcome {
                remaining: BACKOFF_THRESHOLD - entry.fails.len(),
                retry_after: None,
            }
        }
    }

    /// A correct password clears the IP's window.
    pub fn record_success(&mut self, ip: IpAddr) {
        self.entries.remove(&ip);
    }

    /// Live lockouts for `GET /api/security/lockouts`
    /// (Go row shape), newest lock first.
    pub fn list(&mut self, now_ms: i64) -> Vec<Value> {
        self.prune(now_ms);
        let mut rows: Vec<(i64, Value)> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.fails.len() >= BACKOFF_THRESHOLD)
            .map(|(ip, entry)| {
                let oldest = entry.fails.front().copied().unwrap_or(now_ms);
                let last = entry.fails.back().copied().unwrap_or(now_ms);
                (
                    last,
                    json!({
                        "ip": ip.to_string(),
                        "fails": entry.fails.len(),
                        "lockLevel": entry.lock_level,
                        "lockUntil": crate::keys::rfc3339_utc(oldest + BACKOFF_WINDOW_MS),
                        "lastFailAt": crate::keys::rfc3339_utc(last),
                    }),
                )
            })
            .collect();
        rows.sort_by_key(|(last, _)| std::cmp::Reverse(*last));
        rows.into_iter().map(|(_, row)| row).collect()
    }

    /// Clear exactly one IP's bucket (unlock action).
    pub fn unlock(&mut self, ip: &str) -> bool {
        ip.trim()
            .parse::<IpAddr>()
            .is_ok_and(|ip| self.entries.remove(&ip).is_some())
    }

    #[must_use]
    pub fn tracked(&self) -> usize {
        self.entries.len()
    }
}

// ---------- route classification (gate) ----------

/// Gate class for one path (deny-default for `/api/*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteClass {
    /// No session ever: health, version, changelog, auth
    /// status/login/logout, require-login, setup (handler
    /// gates itself), tunnel status, SPA shell/assets.
    Public,
    /// Normal dashboard API: session when login is on.
    Dashboard,
    /// Always-protected: session even when login is off
    /// (auto-issued open-access sessions cover the
    /// login-off operator; client keys never count).
    AlwaysProtected,
    /// Prune/vacuum trio: Go's login-off exception.
    StorageMaintenance,
    /// Database export/import: session, or login-off/
    /// undecided loopback guard, with `x-9r-password`
    /// re-verified when a password is set.
    Database,
    /// `/dashboard/*` page: 302 to `/login` when gated.
    DashboardPage,
    /// Client-key engine lanes (`/v1/*`, `/responses`):
    /// unchanged by dashboard auth.
    Engine,
    /// Everything else (unknown paths 404 as before).
    Other,
}

fn normalized(path: &str) -> &str {
    if path.len() > 1 {
        path.trim_end_matches('/')
    } else {
        path
    }
}

#[must_use]
pub fn classify(path: &str) -> RouteClass {
    let path = normalized(path);
    match path {
        "/health"
        | "/api/health"
        | "/api/version"
        | "/api/version/check"
        | "/api/changelog"
        | "/changelog"
        | "/api/auth/status"
        | "/api/auth/login"
        | "/api/auth/logout"
        | "/api/settings/require-login"
        | "/api/setup"
        | "/api/tunnel/status" => {
            return RouteClass::Public;
        }
        "/api/settings/database" => return RouteClass::Database,
        "/api/settings/database/prune"
        | "/api/settings/database/prune-usage"
        | "/api/settings/database/vacuum" => return RouteClass::StorageMaintenance,
        "/api/shutdown"
        | "/api/version/shutdown"
        | "/api/version/update"
        | "/api/system/restart"
        | "/admin/health/reset"
        | "/api/blocked-ips"
        | "/api/security/lockouts"
        | "/api/auth/totp" => return RouteClass::AlwaysProtected,
        _ => {}
    }
    if path.starts_with("/api/oauth/") && path.ends_with("/auto-import") {
        return RouteClass::AlwaysProtected;
    }
    if path == "/v1" || path.starts_with("/v1/") || path == "/responses" {
        return RouteClass::Engine;
    }
    if path == "/dashboard" || path.starts_with("/dashboard/") {
        return RouteClass::DashboardPage;
    }
    if path.starts_with("/api/") || path == "/api" || path.starts_with("/uploads/") {
        return RouteClass::Dashboard;
    }
    // SPA shell + assets + login/callback pages.
    if matches!(
        path,
        "/" | "/login"
            | "/callback"
            | "/media"
            | "/connections"
            | "/add"
            | "/combos"
            | "/analytics"
            | "/terminal"
            | "/keys"
            | "/settings"
            | "/providers"
            | "/usage"
            | "/quota"
            | "/favicon.ico"
            | "/favicon.svg"
            | "/logo.svg"
            | "/icons.svg"
            | "/sw.js"
            | "/manifest.webmanifest"
            | "/manifest.json"
    ) || path.starts_with("/assets/")
        || path.starts_with("/media-providers/")
        || path.starts_with("/providers/")
        || path.starts_with("/icons/")
    {
        return RouteClass::Public;
    }
    RouteClass::Other
}

/// CSRF check for mutating dashboard requests: `Origin`/
/// `Referer`, when present, must name the `Host` authority;
/// `Sec-Fetch-Site`, when present, must be `same-origin`
/// or `none`. Absent headers pass (curl/device probes);
/// `SameSite=Lax` is the first layer, this is the second.
#[must_use]
pub fn csrf_ok(
    host: Option<&str>,
    origin: Option<&str>,
    referer: Option<&str>,
    sec_fetch_site: Option<&str>,
) -> bool {
    if let Some(site) = sec_fetch_site.map(str::trim).filter(|v| !v.is_empty())
        && !matches!(site, "same-origin" | "none")
    {
        return false;
    }
    let Some(host) = host.map(str::trim).filter(|h| !h.is_empty()) else {
        // No Host to compare against: an Origin-bearing
        // mutation cannot prove same-origin.
        return origin.is_none_or(|v| v.trim().is_empty())
            && referer.is_none_or(|v| v.trim().is_empty());
    };
    for value in [origin, referer] {
        if let Some(value) = value.map(str::trim).filter(|v| !v.is_empty())
            && !crate::keys::origin_matches_host(value, host)
        {
            return false;
        }
    }
    true
}

// ---------- cookies ----------

/// One cookie value out of a `Cookie` header.
#[must_use]
pub fn cookie_value(header: Option<&str>, name: &str) -> Option<String> {
    header?.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        (key.trim() == name).then(|| value.trim().to_string())
    })
}

/// `Set-Cookie` for a fresh session. `ttl_secs: None` is
/// the `never` timeout (no `Max-Age`; server-side expiry
/// is likewise none, revocation still applies).
#[must_use]
pub fn session_cookie(token: &str, ttl_secs: Option<i64>, secure: bool) -> String {
    let mut cookie = format!("{COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/");
    if let Some(ttl) = ttl_secs {
        use std::fmt::Write as _;
        let _ = write!(cookie, "; Max-Age={ttl}");
    }
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

#[must_use]
pub fn clear_cookie(secure: bool) -> String {
    let mut cookie = format!("{COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0");
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

/// Whether the session cookie gets `Secure`: explicit env
/// opt-in, or a loopback peer (a local TLS reverse proxy)
/// asserting `x-forwarded-proto: https`. A LAN peer's
/// forwarded header is never trusted.
#[must_use]
pub fn cookie_secure(peer: Option<IpAddr>, forwarded_proto: Option<&str>) -> bool {
    if std::env::var("AUTH_COOKIE_SECURE").is_ok_and(|v| v == "true") {
        return true;
    }
    peer.is_some_and(crate::keys::is_loopback)
        && forwarded_proto.is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
}

/// `sessionTimeout` setting -> TTL ms (`None` = never).
/// Closed set validated on write; unknown stored values
/// fall back to the 24h default.
#[must_use]
pub fn session_ttl_ms(setting: Option<&str>) -> Option<i64> {
    match setting {
        Some("15m") => Some(15 * 60_000),
        Some("1h") => Some(3_600_000),
        Some("7d") => Some(7 * 86_400_000),
        Some("never") => None,
        _ => Some(86_400_000),
    }
}

// ---------- bind revisit ----------

/// Non-loopback bind verdict: allowed only with requireLogin
/// on + password set + at least one active client key.
/// Refusals name every missing piece; corrupt stores refuse
/// (fail closed). Loopback always passes. Hostnames never
/// reach here (IP literals only parse).
pub fn bind_verdict(data_dir: &Path, ip: IpAddr) -> Result<(), String> {
    if crate::keys::is_loopback(ip) {
        return Ok(());
    }
    let mut missing: Vec<String> = Vec::new();
    match AuthStore::snapshot_at(data_dir) {
        Ok(snapshot) => {
            if snapshot.state != SetupState::On {
                missing.push("requireLogin is not on".to_string());
            }
            if !snapshot.has_password {
                missing.push("no dashboard password is set".to_string());
            }
        }
        Err(error) => missing.push(format!("auth store unreadable ({error})")),
    }
    // Never create the keys DB here: a refused bind attempt
    // must not turn a fresh install into an existing one
    // (fresh detection keys off its absence).
    if crate::keys::KeyStore::db_path(data_dir).exists() {
        match crate::keys::KeyStore::open(data_dir).and_then(|store| store.counts()) {
            Ok((_, active)) if active >= 1 => {}
            Ok(_) => missing.push("no active client key exists".to_string()),
            Err(error) => missing.push(format!("keys store unreadable ({error})")),
        }
    } else {
        missing.push("no active client key exists".to_string());
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "refusing non-loopback bind {ip}: {}; enable dashboard login \
             (Settings > Security), set a password and create an active \
             client key first — there is no escape hatch",
            missing.join(", ")
        ))
    }
}

pub const PLAIN_HTTP_WARNING: &str = "plain HTTP on a non-loopback bind: the dashboard password, session cookie and client keys are sniffable on this network; put 9router-rs behind a tunnel or a TLS reverse proxy";

/// Doctor bind line: mode + verdict + plain-HTTP warning.
#[must_use]
pub fn bind_doctor_line(data_dir: &Path, bind: std::net::SocketAddr) -> String {
    if crate::keys::is_loopback(bind.ip()) {
        return "bind gate: loopback only — ok (non-loopback needs requireLogin on + password + active client key)"
            .to_string();
    }
    match bind_verdict(data_dir, bind.ip()) {
        Ok(()) => format!(
            "bind gate: non-loopback allowed (requireLogin on, password set, active client key); WARNING {PLAIN_HTTP_WARNING}"
        ),
        Err(error) => format!("bind gate: REFUSED — {error}"),
    }
}

/// Legacy auth keys still sitting in raw config (ignored;
/// stripped on next persist).
#[must_use]
pub fn legacy_config_auth_keys(data_dir: &Path) -> Vec<&'static str> {
    let Ok(content) = std::fs::read(data_dir.join("config.json")) else {
        return Vec::new();
    };
    let Ok(raw) = serde_json::from_slice::<Value>(&content) else {
        return Vec::new();
    };
    ["requireLogin", "password", "tokenVersion"]
        .into_iter()
        .filter(|key| raw.get(key).is_some())
        .collect()
}

/// Doctor auth line: state/counts/warnings only.
#[must_use]
pub fn doctor_line(data_dir: &Path, now_ms: i64) -> String {
    let path = AuthStore::db_path(data_dir);
    let legacy = legacy_config_auth_keys(data_dir);
    let legacy_note = if legacy.is_empty() {
        String::new()
    } else {
        format!(
            " WARNING legacy config auth keys ignored ({}; stripped on next settings save)",
            legacy.join(", ")
        )
    };
    if !path.exists() {
        let fresh = fresh_install(data_dir);
        return format!(
            "auth:     {} (no auth store yet){legacy_note}",
            if fresh {
                "fresh install, setup wizard pending (loopback only)"
            } else {
                "not set up, login off (existing install; set a password in Settings > Security to enable)"
            }
        );
    }
    match AuthStore::open(data_dir, None) {
        Ok(store) => match store.snapshot() {
            Ok(snapshot) => {
                let sessions = store.session_count(now_ms);
                let state = match snapshot.state {
                    SetupState::On => "requireLogin ON",
                    SetupState::Off => "requireLogin off",
                    SetupState::Undecided if snapshot.fresh => {
                        "fresh install, setup wizard pending (loopback only)"
                    }
                    SetupState::Undecided => {
                        "not set up, login off (existing install; set a password in Settings > Security to enable)"
                    }
                };
                let hint = if snapshot.has_password {
                    "; forgotten password: `9router-rs auth reset-password` (local only)"
                } else {
                    ""
                };
                format!(
                    "auth:     {state}, password {}, {sessions} live session(s){hint}{legacy_note}",
                    if snapshot.has_password {
                        "set"
                    } else {
                        "not set"
                    }
                )
            }
            Err(error) => format!("auth:     ERROR reading {}: {error}", path.display()),
        },
        Err(error) => format!("auth:     ERROR reading {}: {error}", path.display()),
    }
}

/// CLI `auth reset-password` core: local file access only,
/// works while the server runs (WAL + per-request reads).
/// Returns the operator summary.
pub fn cli_reset_password(data_dir: &Path, now_ms: i64) -> Result<String, String> {
    let mut store = AuthStore::open(data_dir, None)?;
    let had_password = store.snapshot()?.has_password;
    let revoked = store.reset_password(now_ms)?;
    Ok(format!(
        "dashboard password {}cleared, requireLogin off, {revoked} session(s) revoked; \
         set a new password in Settings > Security to re-enable login",
        if had_password { "" } else { "(none was set) " }
    ))
}

/// Recorded core for the rust-anything diff: pure auth
/// shapes (status / require-login / setup-get / login
/// failure / lockout rows / gate class) over one JSON
/// input, mirroring the Go handlers' response construction.
/// Crypto and storage are deliberately outside the
/// recording (Argon2id vs bcrypt is a tagged divergence).
#[must_use]
/// Recursively sort object keys (deterministic marshal).
fn sorted_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|key| (key.clone(), sorted_json(&map[key])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted_json).collect()),
        other => other.clone(),
    }
}

pub fn auth_record(input: &str) -> String {
    let parsed: Value = match serde_json::from_str::<Value>(input) {
        Ok(value) if value.get("op").and_then(Value::as_str).is_some() => value,
        // Unparseable input: the Go wrapper answers status 0.
        _ => return json!({"status": 0}).to_string(),
    };
    let get = |key: &str| parsed.get(key).cloned().unwrap_or(Value::Null);
    let state = SetupState::parse(get("state").as_str().unwrap_or("undecided"));
    let snapshot = AuthSnapshot {
        state,
        fresh: get("fresh").as_bool().unwrap_or(false),
        has_password: get("hasPassword").as_bool().unwrap_or(false),
    };
    let session = get("session").as_bool().unwrap_or(false);
    let local = get("requestIsLocal").as_bool().unwrap_or(false);
    let authenticated = session || snapshot.open_access();
    let op = get("op").as_str().unwrap_or("status").to_string();
    let body = match op.as_str() {
        "require-login" => json!({
            "requireLogin": snapshot.require_login(),
            "tunnelDashboardAccess": false,
            "tunnelUrl": "",
            "tailscaleUrl": "",
            "authenticated": authenticated,
        }),
        "setup-get" => json!({
            "status": state == SetupState::Undecided && snapshot.fresh,
            "databaseType": "sqlite",
            "requestIsLocal": local,
        }),
        "login-fail" => {
            let remaining = get("remaining").as_u64().unwrap_or(4);
            json!({
                "error": format!("Invalid password. {remaining} attempt(s) left before lockout."),
                "remainingBeforeLock": remaining,
            })
        }
        "login-locked" => {
            let retry = get("retryAfter").as_u64().unwrap_or(60);
            json!({
                "error": format!("Too many failed attempts. Try again in {retry}s. {RESET_HINT}"),
                "retryAfter": retry,
                "resetHint": RESET_HINT,
            })
        }
        "login-ok" => json!({"success": true, "mustChangePassword": false}),
        "logout" => json!({"success": true}),
        "totp-get" => json!({
            "enabled": false, "backupCodesRemaining": 0, "hasPendingSetup": false,
        }),
        "classify" => {
            let path_value = get("path");
            let path = path_value.as_str().unwrap_or("");
            json!({"class": format!("{:?}", classify(path))})
        }
        _ => status_view(snapshot, authenticated, local, &serde_json::Map::new()),
    };
    let status = match op.as_str() {
        "login-fail" => 401,
        "login-locked" => 429,
        _ => 200,
    };
    sorted_json(&json!({"status": status, "body": body})).to_string()
}

/// `GET /api/auth/status` body (Go field set; SSO fields
/// report the named gap honestly: password mode, nothing
/// configured).
#[must_use]
pub fn status_view(
    snapshot: AuthSnapshot,
    authenticated: bool,
    request_is_local: bool,
    raw: &serde_json::Map<String, Value>,
) -> Value {
    let branding = |key: &str| {
        raw.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    json!({
        "requireLogin": snapshot.require_login(),
        "authMode": "password",
        "ssoType": "oidc",
        "oidcConfigured": false,
        "oidcLoginLabel": "Sign in with OIDC",
        "samlConfigured": false,
        "samlLoginLabel": "Sign in with SAML SSO",
        "hasPassword": snapshot.has_password,
        "requestIsLocal": request_is_local,
        "initialPasswordSet": false,
        "displayName": "Password user",
        "loginMethod": "Password",
        "authenticated": authenticated,
        "oidcName": Value::Null,
        "oidcEmail": Value::Null,
        "oidcLogin": false,
        "samlName": Value::Null,
        "samlEmail": Value::Null,
        "samlLogin": false,
        "appName": branding("appName"),
        "appTagline": branding("appTagline"),
        "loginLogo": branding("loginLogo"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "9router-auth-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn state_machine_views() {
        let fresh = AuthSnapshot {
            state: SetupState::Undecided,
            fresh: true,
            has_password: false,
        };
        assert!(fresh.require_login());
        assert!(!fresh.gate_requires_session());
        assert!(!fresh.open_access());
        let existing = AuthSnapshot {
            fresh: false,
            ..fresh
        };
        assert!(!existing.require_login());
        assert!(existing.open_access());
        let on = AuthSnapshot {
            state: SetupState::On,
            fresh: false,
            has_password: true,
        };
        assert!(on.require_login() && on.gate_requires_session() && !on.open_access());
        let off = AuthSnapshot {
            state: SetupState::Off,
            ..on
        };
        assert!(!off.require_login() && off.open_access());
    }

    #[test]
    fn fresh_detection_and_store_round_trip() {
        let dir = temp_dir("fresh");
        assert!(fresh_install(&dir));
        let store = AuthStore::open(&dir, Some(true)).expect("open");
        let snapshot = store.snapshot().expect("snapshot");
        assert_eq!(snapshot.state, SetupState::Undecided);
        assert!(snapshot.fresh && !snapshot.has_password);
        drop(store);
        // Existing data flips fresh detection for new dirs.
        let dir2 = temp_dir("existing");
        std::fs::write(dir2.join("config.json"), b"{}").expect("config");
        assert!(!fresh_install(&dir2));
        let store2 = AuthStore::open(&dir2, None).expect("open2");
        assert!(!store2.snapshot().expect("snap2").fresh);
        // 0600 on the DB file.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(AuthStore::db_path(&dir))
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn setup_single_winner_and_sessions_revoke() {
        let dir = temp_dir("race");
        let mut a = AuthStore::open(&dir, Some(true)).expect("a");
        let mut b = AuthStore::open(&dir, Some(true)).expect("b");
        let hash = hash_password("correct horse battery").expect("hash");
        assert!(a.setup_decide(Some(&hash), 1000).expect("winner"));
        assert!(!b.setup_decide(None, 1001).expect("loser"));
        let snapshot = b.snapshot().expect("snap");
        assert_eq!(snapshot.state, SetupState::On);
        assert!(snapshot.has_password);
        // Session lifecycle: create, valid, expire, revoke.
        let token = a.create_session(2000, Some(60_000)).expect("session");
        assert!(a.session_valid(&token, 3000));
        assert!(!a.session_valid(&token, 62_001));
        let token2 = a.create_session(2000, None).expect("session2");
        assert!(a.session_valid(&token2, i64::MAX / 2));
        assert!(a.delete_session(&token2));
        assert!(!a.session_valid(&token2, 3000));
        // Password change revokes all.
        let token3 = a.create_session(2000, None).expect("session3");
        let hash2 = hash_password("another password 9").expect("hash2");
        a.set_password(&hash2, None, 4000).expect("change");
        assert!(!a.session_valid(&token3, 5000));
        assert!(verify_password(
            "another password 9",
            &a.password_hash().expect("hash read").expect("some")
        ));
        assert!(!verify_password(
            "correct horse battery",
            &a.password_hash().expect("hash read").expect("some")
        ));
        // CLI reset clears + decides off.
        let token4 = a.create_session(2000, None).expect("session4");
        let summary = cli_reset_password(&dir, 6000).expect("reset");
        assert!(summary.contains("requireLogin off"), "{summary}");
        assert!(!a.session_valid(&token4, 7000));
        let snapshot = a.snapshot().expect("snap after reset");
        assert_eq!(snapshot.state, SetupState::Off);
        assert!(!snapshot.has_password);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn argon2_phc_params_and_dummy() {
        let hash = hash_password("password-123").expect("hash");
        assert!(
            hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
            "{hash}"
        );
        assert!(verify_password("password-123", &hash));
        assert!(!verify_password("password-124", &hash));
        assert!(!verify_password("123456", &hash));
        verify_dummy("whatever");
        assert!(validate_new_password("short").is_err());
        assert!(validate_new_password("").is_err());
        assert!(validate_new_password(&"x".repeat(1025)).is_err());
        assert!(validate_new_password("long enough").is_ok());
    }

    #[test]
    fn backoff_threshold_lockout_unlock() {
        let ip: IpAddr = "192.168.1.9".parse().expect("ip");
        let mut backoff = LoginBackoff::new();
        for (index, remaining) in [4, 3, 2, 1, 0].into_iter().enumerate() {
            let outcome = backoff.record_failure(ip, 1000 + i64::try_from(index).unwrap());
            assert_eq!(outcome.remaining, remaining);
            assert_eq!(outcome.retry_after, None);
        }
        let locked = backoff.record_failure(ip, 2000);
        assert!(
            locked
                .retry_after
                .is_some_and(|secs| (1..=60).contains(&secs))
        );
        let rows = backoff.list(2000);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["ip"], json!("192.168.1.9"));
        assert!(rows[0]["lockLevel"].as_u64().unwrap_or(0) >= 1);
        assert!(backoff.unlock("192.168.1.9"));
        assert_eq!(backoff.list(2000).len(), 0);
        // Success clears; window expiry clears.
        backoff.record_failure(ip, 3000);
        backoff.record_success(ip);
        assert_eq!(backoff.tracked(), 0);
        backoff.record_failure(ip, 3000);
        assert_eq!(backoff.list(3000 + BACKOFF_WINDOW_MS + 1).len(), 0);
    }

    #[test]
    fn classify_gate_matrix() {
        for (path, class) in [
            ("/health", RouteClass::Public),
            ("/api/health/", RouteClass::Public),
            ("/api/auth/status", RouteClass::Public),
            ("/api/auth/login", RouteClass::Public),
            ("/api/setup", RouteClass::Public),
            ("/api/settings/require-login", RouteClass::Public),
            ("/api/version/check", RouteClass::Public),
            ("/api/changelog", RouteClass::Public),
            ("/api/tunnel/status", RouteClass::Public),
            ("/login", RouteClass::Public),
            ("/assets/app.js", RouteClass::Public),
            ("/api/settings", RouteClass::Dashboard),
            ("/api/keys", RouteClass::Dashboard),
            ("/api/unknown-thing", RouteClass::Dashboard),
            ("/uploads/logo.png", RouteClass::Dashboard),
            ("/api/security/lockouts", RouteClass::AlwaysProtected),
            ("/api/auth/totp", RouteClass::AlwaysProtected),
            ("/api/system/restart", RouteClass::AlwaysProtected),
            ("/api/version/update", RouteClass::AlwaysProtected),
            ("/api/settings/database", RouteClass::Database),
            (
                "/api/settings/database/prune",
                RouteClass::StorageMaintenance,
            ),
            (
                "/api/settings/database/vacuum",
                RouteClass::StorageMaintenance,
            ),
            ("/api/settings/database/stats", RouteClass::Dashboard),
            ("/dashboard/keys", RouteClass::DashboardPage),
            ("/v1/chat/completions", RouteClass::Engine),
            ("/responses", RouteClass::Engine),
            ("/nope", RouteClass::Other),
            ("/api/auth/reset-password", RouteClass::Dashboard),
        ] {
            assert_eq!(classify(path), class, "{path}");
        }
    }

    #[test]
    fn csrf_and_cookie_shapes() {
        assert!(csrf_ok(Some("127.0.0.1:20128"), None, None, None));
        assert!(csrf_ok(
            Some("127.0.0.1:20128"),
            Some("http://127.0.0.1:20128"),
            None,
            Some("same-origin")
        ));
        assert!(!csrf_ok(
            Some("127.0.0.1:20128"),
            Some("http://evil.example"),
            None,
            None
        ));
        assert!(!csrf_ok(
            Some("127.0.0.1:20128"),
            None,
            None,
            Some("cross-site")
        ));
        let cookie = session_cookie("abc", Some(86_400), false);
        assert_eq!(
            cookie,
            "auth_token=abc; HttpOnly; SameSite=Lax; Path=/; Max-Age=86400"
        );
        assert!(session_cookie("abc", None, true).ends_with("; Secure"));
        assert_eq!(
            cookie_value(Some("x=1; auth_token=tok; y=2"), "auth_token"),
            Some("tok".to_string())
        );
        assert_eq!(session_ttl_ms(Some("15m")), Some(900_000));
        assert_eq!(session_ttl_ms(Some("never")), None);
        assert_eq!(session_ttl_ms(Some("bogus")), Some(86_400_000));
        assert_eq!(session_ttl_ms(None), Some(86_400_000));
        // x-forwarded-proto is trusted only from a loopback
        // peer (local TLS proxy); a LAN peer cannot assert
        // Secure, and unknown peer fails closed.
        let lo: IpAddr = "127.0.0.1".parse().expect("lo");
        let lan: IpAddr = "192.168.1.9".parse().expect("lan");
        assert!(cookie_secure(Some(lo), Some("https")));
        assert!(!cookie_secure(Some(lo), Some("http")));
        assert!(!cookie_secure(Some(lo), None));
        assert!(!cookie_secure(Some(lan), Some("https")));
        assert!(!cookie_secure(None, Some("https")));
    }

    #[test]
    fn session_cap_evicts_oldest_and_hash_at_rest() {
        let dir = temp_dir("cap");
        let mut store = AuthStore::open(&dir, Some(false)).expect("store");
        let first = store.create_session(1000, None).expect("first");
        // Only the SHA-256 is stored, never the bearer token.
        let stored: String = store
            .conn
            .query_row("SELECT token_hash FROM sessions", [], |row| row.get(0))
            .expect("row");
        assert_ne!(stored, first);
        assert_eq!(stored, router_core::sha256::sha256_hex(first.as_bytes()));
        let mut last = String::new();
        for index in 0..MAX_SESSIONS {
            last = store.create_session(2000 + index, None).expect("fill");
        }
        assert_eq!(store.session_count(3000), MAX_SESSIONS);
        assert!(!store.session_valid(&first, 3000), "oldest evicted");
        assert!(store.session_valid(&last, 3000));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bind_matrix_names_missing_pieces() {
        let dir = temp_dir("bind");
        let lan: IpAddr = "0.0.0.0".parse().expect("ip");
        assert!(bind_verdict(&dir, "127.0.0.1".parse().expect("lo")).is_ok());
        let err = bind_verdict(&dir, lan).expect_err("refused");
        assert!(err.contains("requireLogin is not on"), "{err}");
        assert!(err.contains("no dashboard password"), "{err}");
        assert!(err.contains("no active client key"), "{err}");
        // Password + login on, still no key.
        let mut store = AuthStore::open(&dir, Some(false)).expect("store");
        let hash = hash_password("password-123").expect("hash");
        store.set_password(&hash, Some(true), 1000).expect("set");
        drop(store);
        let err = bind_verdict(&dir, lan).expect_err("still refused");
        assert!(err.contains("no active client key"), "{err}");
        assert!(!err.contains("requireLogin"), "{err}");
        // Active key completes the matrix.
        let mut keys = crate::keys::KeyStore::open(&dir).expect("keys");
        let outcome = crate::keys::apply_op(
            &mut keys,
            "create",
            "",
            r#"{"name":"lan"}"#,
            "2026-12-23T00:00:00Z",
            &crate::keys::mint,
        );
        assert_eq!(outcome.status, 200);
        drop(keys);
        assert!(bind_verdict(&dir, lan).is_ok());
        let line = bind_doctor_line(&dir, "0.0.0.0:20128".parse().expect("addr"));
        assert!(line.contains("plain HTTP"), "{line}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_store_is_loud() {
        let dir = temp_dir("corrupt");
        std::fs::write(AuthStore::db_path(&dir), b"not a database").expect("seed");
        assert!(AuthStore::open(&dir, Some(false)).is_err());
        assert!(AuthStore::snapshot_at(&dir).is_err());
        let line = doctor_line(&dir, 1000);
        assert!(line.contains("ERROR"), "{line}");
        let err = bind_verdict(&dir, "0.0.0.0".parse().expect("ip")).expect_err("refused");
        assert!(err.contains("auth store unreadable"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
