//! Zen session identity and opencode header shaping.
//!
//! Ported from bansos-router-go `internal/upstreams/clients.go`
//! (identity + headers half) under rust-anything: recorded through
//! wrappers that inject the full state (identity file, local OpenCode
//! DB fixture, cache, burned session, rotation count, env) and
//! normalize freshly minted values to placeholders
//! (`porting/README.md`).
//!
//! The gate keys free quota to IP plus session identity: a burned
//! (rate-limited) session is discarded, a fresh rotated identity is
//! minted, and the UA pool + TLS fingerprint variant advance with the
//! rotation count. Inbound opencode session headers pass through
//! verbatim so the upstream sees the harness's own identity — unless
//! that session is the burned one.
//!
//! Named gaps: reading the local OpenCode SQLite DB itself is a later
//! unit — [`ZenIdentityStore::local_identity`] is injected by the
//! caller until then. Env override names are this fork's own
//! (`ROUTER_OPENCODE_UA`, `ROUTER_ZEN_ROTATION`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use router_translator::value::Value;

/// Env pin for the opencode user agent.
pub const OPENCODE_UA_ENV: &str = "ROUTER_OPENCODE_UA";
/// Env kill switch: `off` disables identity rotation.
pub const ZEN_ROTATION_ENV: &str = "ROUTER_ZEN_ROTATION";

const OPENCODE_UA_FALLBACK: &str = "latest/2.1.3/cli";
const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const IDENTITY_CACHE_TTL_MS: i64 = 30_000;

/// UA pool indexed by `rotation_count % len`.
const ZEN_UA_POOL: [&str; 3] = [
    "opencode/latest/2.1.3/cli",
    "opencode/latest/2.6.4/cli",
    "opencode/local/2.6.4/cli",
];

const PASSTHROUGH_HEADERS: [&str; 9] = [
    "user-agent",
    "x-opencode-client",
    "x-opencode-project",
    "x-opencode-session",
    "x-opencode-session-id",
    "x-opencode-parent-session-id",
    "x-session-affinity",
    "x-session-id",
    "x-parent-session-id",
];

/// One Zen session identity, persisted as `zen-identity.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ZenIdentity {
    pub session: String,
    pub project: String,
    pub parent: String,
    pub rotated: bool,
    pub supersedes: String,
}

impl ZenIdentity {
    /// Serialize as the identity file: Go `json.MarshalIndent`
    /// (2-space, field order, `omitempty`, HTML escaping).
    #[must_use]
    pub fn to_file_json(&self) -> String {
        fn esc(s: &str) -> String {
            // Go encoding/json string with HTML escaping on.
            Value::from(s)
                .to_json_string()
                .replace('<', "\\u003c")
                .replace('>', "\\u003e")
                .replace('&', "\\u0026")
        }
        let mut lines = vec![
            format!("  \"session\": {}", esc(&self.session)),
            format!("  \"project\": {}", esc(&self.project)),
        ];
        if !self.parent.is_empty() {
            lines.push(format!("  \"parent\": {}", esc(&self.parent)));
        }
        if self.rotated {
            lines.push("  \"rotated\": true".to_string());
        }
        if !self.supersedes.is_empty() {
            lines.push(format!("  \"supersedes\": {}", esc(&self.supersedes)));
        }
        format!("{{\n{}\n}}", lines.join(",\n"))
    }

    /// Parse the identity file with Go `json.Unmarshal` semantics:
    /// case-insensitive keys, last duplicate wins, `null` leaves the
    /// zero value, unknown fields ignored, type mismatch fails.
    #[must_use]
    pub fn from_file_json(text: &str) -> Option<ZenIdentity> {
        let value = Value::parse(text).ok()?;
        let Value::Object(members) = value else {
            return None;
        };
        let mut identity = ZenIdentity::default();
        for (key, val) in &members {
            let field = key.to_ascii_lowercase();
            match field.as_str() {
                "session" | "project" | "parent" | "supersedes" => {
                    let slot = match field.as_str() {
                        "session" => &mut identity.session,
                        "project" => &mut identity.project,
                        "parent" => &mut identity.parent,
                        _ => &mut identity.supersedes,
                    };
                    match val {
                        Value::String(s) => slot.clone_from(s),
                        Value::Null => {}
                        _ => return None,
                    }
                }
                "rotated" => match val {
                    Value::Bool(b) => identity.rotated = *b,
                    Value::Null => {}
                    _ => return None,
                },
                _ => {}
            }
        }
        Some(identity)
    }
}

/// The opencode UA under an env pin: `opencode/<pin>`, pin already
/// prefixed kept, empty pin is the fallback.
#[must_use]
pub fn open_code_ua(ua_env: &str) -> String {
    let pin = ua_env.trim();
    if pin.is_empty() {
        return format!("opencode/{OPENCODE_UA_FALLBACK}");
    }
    if pin.starts_with("opencode/") {
        pin.to_string()
    } else {
        format!("opencode/{pin}")
    }
}

/// UA for a rotation count: env pin wins over the pool.
///
/// # Errors
/// The recorded Go panic text for a negative count (pool index).
pub fn zen_ua_for_count(count: i64, ua_env: &str) -> Result<String, String> {
    if !ua_env.trim().is_empty() {
        return Ok(open_code_ua(ua_env));
    }
    let index = count % i64::try_from(ZEN_UA_POOL.len()).unwrap_or(3);
    usize::try_from(index)
        .ok()
        .and_then(|i| ZEN_UA_POOL.get(i))
        .map(|ua| (*ua).to_string())
        .ok_or_else(|| format!("runtime error: index out of range [{index}]"))
}

/// Rotation kill switch: only `off` (trimmed, case-insensitive).
#[must_use]
pub fn zen_rotation_disabled(rotation_env: &str) -> bool {
    rotation_env.trim().eq_ignore_ascii_case("off")
}

/// 48-bit value as 12 lowercase hex digits, descending-layout time
/// component of session/request ids.
#[must_use]
pub fn time_hex_from(value: u64) -> String {
    let masked = value & ((1u64 << 48) - 1);
    let mut out = String::with_capacity(12);
    for i in 0..6 {
        let byte = (masked >> (40 - 8 * i)) & 0xff;
        {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
        }
    }
    out
}

/// 14 random bytes as base62 (byte % 62), the id suffix.
#[must_use]
pub fn unstable_random(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|c| BASE62[usize::from(*c) % 62] as char)
        .collect()
}

/// Session id layout: `ses_` + inverted time hex + base62 suffix, so
/// ids sort descending by creation time.
#[must_use]
pub fn session_id_at(ts_millis: i64, counter: i64, random: &[u8]) -> String {
    let current = ts_millis
        .cast_unsigned()
        .wrapping_mul(0x1000)
        .wrapping_add(counter.cast_unsigned());
    format!("ses_{}{}", time_hex_from(!current), unstable_random(random))
}

/// Request id layout: `msg_` + time hex + base62 suffix.
#[must_use]
pub fn request_id_at(ts_millis: i64, random: &[u8]) -> String {
    let current = ts_millis
        .cast_unsigned()
        .wrapping_mul(0x1000)
        .wrapping_add(1);
    format!("msg_{}{}", time_hex_from(current), unstable_random(random))
}

/// Go `http.CanonicalHeaderKey`: first and post-dash letters upper,
/// rest lower; invalid field bytes leave the key unchanged.
#[must_use]
pub fn canonical_header_key(key: &str) -> String {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic() && b != b':') {
        return key.to_string();
    }
    let mut out = String::with_capacity(key.len());
    let mut upper = true;
    for ch in key.chars() {
        if upper {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push(ch.to_ascii_lowercase());
        }
        upper = ch == '-';
    }
    out
}

/// `http.Header.Get`: canonical-key lookup, first value, `""` absent.
#[must_use]
pub fn header_get<'a>(headers: &'a BTreeMap<String, Vec<String>>, name: &str) -> &'a str {
    headers
        .get(&canonical_header_key(name))
        .and_then(|values| values.first())
        .map_or("", String::as_str)
}

/// Lowercase every key; a key already lowercase wins over a
/// canonical-case duplicate, as recorded.
#[must_use]
pub fn lower_header_clone(prev: &BTreeMap<String, Vec<String>>) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (key, values) in prev {
        let lower = key.to_lowercase();
        if lower == *key {
            out.insert(lower, values.clone());
        } else {
            out.entry(lower).or_insert_with(|| values.clone());
        }
    }
    out
}

/// One SQLite cell for identity row selection.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SqliteCell {
    /// `"null"` | `"int"` | `"float"` | `"text"` | `"blob"`.
    pub kind: String,
    pub int: i64,
    pub float: f64,
    pub text: String,
}

/// Rank a `time_updated`/`time_created` cell: numeric by value, text
/// (ISO timestamps) lexicographically after numeric zeroes.
#[must_use]
#[allow(clippy::cast_precision_loss)] // Go float64(cell.Int), exact semantics
pub fn sqlite_order_key(cell: &SqliteCell) -> (f64, String) {
    match cell.kind.as_str() {
        "int" => (cell.int as f64, String::new()),
        "float" => (cell.float, String::new()),
        "text" => match cell.text.parse::<f64>() {
            Ok(n) => (n, String::new()),
            Err(_) => (0.0, cell.text.clone()),
        },
        _ => (0.0, String::new()),
    }
}

/// Pick the newest identity from `session_v2` rows, falling back to
/// legacy `session` rows.
#[must_use]
pub fn pick_local_identity(
    session_v2: &[BTreeMap<String, SqliteCell>],
    session: &[BTreeMap<String, SqliteCell>],
) -> Option<ZenIdentity> {
    for (rows, order_by) in [(session_v2, "time_updated"), (session, "time_created")] {
        let mut best: Option<ZenIdentity> = None;
        let mut best_key = 0.0f64;
        let mut best_text = String::new();
        for row in rows {
            let (Some(id), Some(project)) = (row.get("id"), row.get("project_id")) else {
                continue;
            };
            if id.kind != "text"
                || project.kind != "text"
                || id.text.is_empty()
                || project.text.is_empty()
            {
                continue;
            }
            let (key, text) = row
                .get(order_by)
                .map_or((0.0, String::new()), sqlite_order_key);
            if best.is_none()
                || key > best_key
                || (key.total_cmp(&best_key).is_eq() && text > best_text)
            {
                best = Some(ZenIdentity {
                    session: id.text.clone(),
                    project: project.text.clone(),
                    ..ZenIdentity::default()
                });
                best_key = key;
                best_text = text;
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

fn go_filepath_join(parts: &[&str]) -> String {
    // filepath.Join on unix: join with /, then Clean.
    let joined = parts
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        return ".".to_string();
    }
    let absolute = joined.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if stack.last().is_some_and(|last| *last != "..") {
                    stack.pop();
                } else if !absolute {
                    stack.push("..");
                }
            }
            _ => stack.push(part),
        }
    }
    let cleaned = stack.join("/");
    if absolute {
        format!("/{cleaned}")
    } else if cleaned.is_empty() {
        ".".to_string()
    } else {
        cleaned
    }
}

/// Local OpenCode DB candidate paths, in probe order.
#[must_use]
pub fn identity_candidates(home: &str, local_app_data: &str) -> Vec<String> {
    let mut candidates = vec![
        go_filepath_join(&[home, ".local", "share", "opencode", "opencode.db"]),
        go_filepath_join(&[
            home,
            "Library",
            "Application Support",
            "opencode",
            "opencode.db",
        ]),
    ];
    if !local_app_data.is_empty() {
        candidates.push(go_filepath_join(&[
            local_app_data,
            "opencode",
            "opencode.db",
        ]));
    }
    candidates
}

/// Where minted randomness comes from. `Deterministic` exists for
/// tests and the recording port; production uses the OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RandomSource {
    Os,
    Deterministic(u64),
}

/// Stateful Zen identity: cache, burned session, rotation count, and
/// the identity file under `dir`.
/// Rotation outcome: (headers, TLS variant, generation now
/// current) from [`ZenIdentityStore::rotate_cas`].
pub type RotatedIdentity = (BTreeMap<String, Vec<String>>, i64, u64);

#[derive(Debug, Clone)]
pub struct ZenIdentityStore {
    pub dir: PathBuf,
    pub cached: Option<ZenIdentity>,
    /// Last identity check, unix millis (injected clock).
    pub last_check_ms: i64,
    pub rotation_count: i64,
    /// Monotonic identity generation: bumped whenever the
    /// stored identity changes (rotation mint or caller
    /// passthrough save). Parallel panel legs snapshot it
    /// before executing outside the store lock and CAS on
    /// rotation write-back, so a stale leg adopts the newer
    /// rotation instead of overwriting it (Pax blocker).
    pub generation: u64,
    pub burned: String,
    pub ua_env: String,
    pub rotation_env: String,
    /// Newest local OpenCode DB identity, injected until the SQLite
    /// reader unit lands.
    pub local_identity: Option<ZenIdentity>,
    pub random: RandomSource,
    last_session_ts: i64,
    session_counter: i64,
    deterministic_counter: u64,
}

impl ZenIdentityStore {
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            cached: None,
            last_check_ms: i64::MIN / 2,
            rotation_count: 0,
            generation: 0,
            burned: String::new(),
            ua_env: std::env::var(OPENCODE_UA_ENV).unwrap_or_default(),
            rotation_env: std::env::var(ZEN_ROTATION_ENV).unwrap_or_default(),
            local_identity: None,
            random: RandomSource::Os,
            last_session_ts: 0,
            session_counter: 0,
            deterministic_counter: 0,
        }
    }

    fn identity_file(&self) -> PathBuf {
        self.dir.join("zen-identity.json")
    }

    fn random_bytes(&mut self, n: usize) -> Vec<u8> {
        match self.random {
            RandomSource::Deterministic(seed) => {
                self.deterministic_counter += 1;
                let base = seed.wrapping_add(self.deterministic_counter.wrapping_mul(0x9e37_79b9));
                (0..n)
                    .map(|i| {
                        let mixed = base
                            .wrapping_add((i as u64).wrapping_mul(0x2545_f491))
                            .rotate_left(23);
                        u8::try_from((mixed >> 32) & 0xff).unwrap_or(0)
                    })
                    .collect()
            }
            RandomSource::Os => {
                let mut buf = vec![0u8; n];
                if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
                    use std::io::Read as _;
                    if file.read_exact(&mut buf).is_ok() {
                        return buf;
                    }
                }
                // Fallback: time/pid xorshift. Identity ids only need
                // uniqueness shape, not cryptographic strength.
                let mut state = now_ms().cast_unsigned()
                    ^ (u64::from(std::process::id()) << 32)
                    ^ 0x2545_f491_4f6c_dd1d;
                for byte in &mut buf {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    *byte = u8::try_from((state >> 32) & 0xff).unwrap_or(0);
                }
                buf
            }
        }
    }

    fn random_hex(&mut self, n: usize) -> String {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(n * 2);
        for b in self.random_bytes(n) {
            let _ = write!(out, "{b:02x}");
        }
        out
    }

    fn generate_session_id(&mut self, now: i64) -> String {
        if now != self.last_session_ts {
            self.last_session_ts = now;
            self.session_counter = 0;
        }
        self.session_counter += 1;
        let random = self.random_bytes(14);
        session_id_at(now, self.session_counter, &random)
    }

    fn generate_request_id(&mut self, now: i64) -> String {
        let random = self.random_bytes(14);
        request_id_at(now, &random)
    }

    fn hydrate_burned(&mut self, identity: &ZenIdentity) {
        if !identity.supersedes.is_empty() {
            self.burned.clone_from(&identity.supersedes);
        }
    }

    fn save(&mut self, identity: &ZenIdentity, now: i64) {
        let unchanged = self.cached.as_ref() == Some(identity);
        if !unchanged && self.cached.is_some() {
            self.generation = self.generation.wrapping_add(1);
        }
        self.cached = Some(identity.clone());
        self.last_check_ms = now;
        self.hydrate_burned(identity);
        if unchanged {
            return;
        }
        let _ = std::fs::create_dir_all(&self.dir);
        if std::fs::write(self.identity_file(), identity.to_file_json()).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = std::fs::set_permissions(
                    self.identity_file(),
                    std::fs::Permissions::from_mode(0o600),
                );
            }
        }
    }

    fn read_identity_file(&self) -> Option<ZenIdentity> {
        let text = std::fs::read_to_string(self.identity_file()).ok()?;
        let parsed = ZenIdentity::from_file_json(&text)?;
        if parsed.session.is_empty() || parsed.project.is_empty() {
            return None;
        }
        Some(parsed)
    }

    /// Load the current identity: 30s cache, then a rotated identity
    /// file (adopting a genuinely new local DB session over it), then
    /// the local DB, then the plain identity file, then a synthetic
    /// fallback saved for next time.
    pub fn load(&mut self, now: i64) -> ZenIdentity {
        if let Some(cached) = self.cached.clone()
            && now - self.last_check_ms < IDENTITY_CACHE_TTL_MS
        {
            self.hydrate_burned(&cached);
            return cached;
        }
        self.last_check_ms = now;

        if let Some(parsed) = self.read_identity_file()
            && parsed.rotated
        {
            if let Some(local) = self.local_identity.clone()
                && local.session != parsed.supersedes
            {
                self.hydrate_burned(&parsed);
                let mut local = local;
                local.rotated = false;
                local.supersedes = String::new();
                self.save(&local, now);
                self.hydrate_burned(&parsed);
                return local;
            }
            self.cached = Some(parsed.clone());
            self.hydrate_burned(&parsed);
            return parsed;
        }

        if let Some(local) = self.local_identity.clone() {
            self.hydrate_burned(&local);
            self.save(&local, now);
            return local;
        }
        if let Some(parsed) = self.read_identity_file() {
            self.cached = Some(parsed.clone());
            self.hydrate_burned(&parsed);
            return parsed;
        }
        let fallback = ZenIdentity {
            session: self.generate_session_id(now),
            project: self.random_hex(20),
            ..ZenIdentity::default()
        };
        self.save(&fallback, now);
        fallback
    }

    fn mint_rotated(&mut self, burned: &str, now: i64) -> ZenIdentity {
        self.rotation_count += 1;
        let session = self.generate_session_id(now);
        let mut parent = self.generate_session_id(now);
        while parent == session {
            parent = self.generate_session_id(now);
        }
        let identity = ZenIdentity {
            session,
            project: self.random_hex(20),
            parent,
            rotated: true,
            supersedes: burned.to_string(),
        };
        self.burned = burned.to_string();
        self.save(&identity, now);
        identity
    }

    /// TLS fingerprint variant for the current rotation count.
    #[must_use]
    pub fn fingerprint_variant(&self) -> i64 {
        self.rotation_count % 4
    }

    /// Shape opencode headers for one attempt: passthrough identity,
    /// burned-session discard, UA precedence (env pin > rotated pool >
    /// caller > fallback), trace headers, optional request id.
    ///
    /// # Errors
    /// The recorded Go panic text when a rotated identity meets a
    /// negative rotation count (pool index).
    #[allow(clippy::too_many_lines)] // one recorded header-shaping pass
    pub fn opencode_headers(
        &mut self,
        caller: Option<&BTreeMap<String, Vec<String>>>,
        with_request_header: bool,
        now: i64,
    ) -> Result<BTreeMap<String, String>, String> {
        let mut headers: BTreeMap<String, String> = BTreeMap::new();
        if let Some(caller) = caller {
            for name in PASSTHROUGH_HEADERS {
                let value = header_get(caller, name);
                if value.is_empty() {
                    continue;
                }
                if name == "user-agent" {
                    if value.starts_with("opencode/") {
                        headers.insert("User-Agent".to_string(), value.to_string());
                    }
                } else {
                    headers.insert(name.to_string(), value.to_string());
                }
            }
        }

        let mut identity = self.load(now);
        let burned = self.burned.clone();
        let caller_session = headers
            .get("x-opencode-session")
            .cloned()
            .unwrap_or_default();
        let caller_burned = !burned.is_empty() && caller_session == burned;
        let identity_burned = !burned.is_empty() && identity.session == burned;
        if identity_burned
            && (caller_burned || caller_session.is_empty())
            && !zen_rotation_disabled(&self.rotation_env)
        {
            identity = self.load(now);
            if identity.session == burned {
                identity = self.mint_rotated(&burned, now);
            }
        }
        if caller_burned {
            for name in [
                "x-opencode-session",
                "x-opencode-session-id",
                "x-opencode-parent-session-id",
                "x-session-affinity",
                "x-session-id",
                "x-parent-session-id",
                "x-opencode-project",
            ] {
                headers.remove(name);
            }
        } else if headers
            .get("x-opencode-session")
            .is_some_and(|v| !v.is_empty())
            && headers
                .get("x-opencode-project")
                .is_some_and(|v| !v.is_empty())
        {
            self.save(
                &ZenIdentity {
                    session: headers["x-opencode-session"].clone(),
                    project: headers["x-opencode-project"].clone(),
                    parent: headers
                        .get("x-opencode-parent-session-id")
                        .cloned()
                        .unwrap_or_default(),
                    ..ZenIdentity::default()
                },
                now,
            );
        }

        let trace_id = self.random_hex(16);
        let span_id = self.random_hex(8);
        let parent_span_id = self.random_hex(8);
        let session = headers
            .get("x-opencode-session")
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| identity.session.clone());
        let project = headers
            .get("x-opencode-project")
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| identity.project.clone());
        let parent = headers
            .get("x-opencode-parent-session-id")
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| identity.parent.clone());

        if !self.ua_env.trim().is_empty() {
            headers.insert("User-Agent".to_string(), open_code_ua(&self.ua_env));
        } else if identity.rotated {
            headers.insert(
                "User-Agent".to_string(),
                zen_ua_for_count(self.rotation_count, &self.ua_env)?,
            );
        } else if !headers.contains_key("User-Agent") {
            headers.insert("User-Agent".to_string(), open_code_ua(&self.ua_env));
        }
        headers
            .entry("authorization".to_string())
            .or_insert_with(|| "Bearer public".to_string());
        headers
            .entry("x-opencode-client".to_string())
            .or_insert_with(|| "cli".to_string());
        headers.insert("x-opencode-project".to_string(), project);
        headers.insert("x-opencode-session".to_string(), session.clone());
        headers
            .entry("x-opencode-session-id".to_string())
            .or_insert_with(|| session.clone());
        if !parent.is_empty() {
            headers.insert("x-opencode-parent-session-id".to_string(), parent.clone());
        }
        // Upstream opencode @0c3831e model-request.ts:538-551:
        // affinity (root/parent session) rides x-session-affinity,
        // X-Session-Id and x-opencode-session; stable per conversation.
        let affinity = if parent.is_empty() { session } else { parent };
        headers.insert("x-session-affinity".to_string(), affinity.clone());
        headers.insert("x-session-id".to_string(), affinity);
        headers
            .entry("b3".to_string())
            .or_insert_with(|| format!("{trace_id}-{span_id}-1-{parent_span_id}"));
        headers
            .entry("traceparent".to_string())
            .or_insert_with(|| format!("00-{trace_id}-{span_id}-01"));
        if with_request_header {
            let request = self.generate_request_id(now);
            headers.insert("x-opencode-request".to_string(), request);
        }
        Ok(headers)
    }

    /// Replacement header set (lowercase keys) carrying
    /// `identity`, preserving non-identity entries of `prev`.
    fn headers_for(
        &mut self,
        prev: &BTreeMap<String, Vec<String>>,
        identity: &ZenIdentity,
        now: i64,
    ) -> Result<BTreeMap<String, Vec<String>>, String> {
        let ua = zen_ua_for_count(self.rotation_count, &self.ua_env)?;
        let mut out = lower_header_clone(prev);
        for name in [
            "x-opencode-session",
            "x-opencode-session-id",
            "x-opencode-parent-session-id",
            "x-session-affinity",
            "x-session-id",
            "x-parent-session-id",
            "x-opencode-project",
            "user-agent",
            "b3",
            "traceparent",
            "x-opencode-request",
        ] {
            out.remove(name);
        }
        let trace_id = self.random_hex(16);
        let span_id = self.random_hex(8);
        let parent_span_id = self.random_hex(8);
        out.insert(
            "x-opencode-session-id".to_string(),
            vec![identity.session.clone()],
        );
        out.insert(
            "x-opencode-session".to_string(),
            vec![identity.session.clone()],
        );
        out.insert(
            "x-opencode-parent-session-id".to_string(),
            vec![identity.parent.clone()],
        );
        out.insert(
            "x-session-affinity".to_string(),
            vec![identity.parent.clone()],
        );
        // X-Session-Id carries affinity (parent), not the rotated
        // session id (model-request.ts:548).
        out.insert("x-session-id".to_string(), vec![identity.parent.clone()]);
        out.insert(
            "x-opencode-project".to_string(),
            vec![identity.project.clone()],
        );
        out.insert("user-agent".to_string(), vec![ua]);
        out.insert(
            "b3".to_string(),
            vec![format!("{trace_id}-{span_id}-1-{parent_span_id}")],
        );
        out.insert(
            "traceparent".to_string(),
            vec![format!("00-{trace_id}-{span_id}-01")],
        );
        let request = self.generate_request_id(now);
        out.insert("x-opencode-request".to_string(), vec![request]);
        out.entry("x-opencode-client".to_string())
            .or_insert_with(|| vec!["cli".to_string()]);
        out.entry("authorization".to_string())
            .or_insert_with(|| vec!["Bearer <redacted>".to_string()]);
        Ok(out)
    }

    /// Burn the current identity and mint a fresh one, returning the
    /// complete replacement header set (lowercase keys) plus the TLS
    /// variant. Disabled rotation returns a lowercase clone unchanged.
    ///
    /// # Errors
    /// The recorded Go panic text when the rotation count is negative
    /// enough to index the UA pool below zero.
    pub fn rotate(
        &mut self,
        prev: &BTreeMap<String, Vec<String>>,
        now: i64,
    ) -> Result<(BTreeMap<String, Vec<String>>, i64), String> {
        let (headers, variant, _) = self.rotate_cas(prev, self.generation, now)?;
        Ok((headers, variant))
    }

    /// CAS rotation for parallel legs executing outside the
    /// store lock: the leg snapshots `generation` with its
    /// headers; on a 429 it re-locks and rotates only when
    /// the generation is unchanged. A stale generation means
    /// another leg already rotated — adopt that newer
    /// identity's headers without minting, so no rotation or
    /// burned-session record is overwritten or lost, and
    /// identity churn stays bounded under a panel-wide 429.
    /// Returns (headers, TLS variant, generation now current).
    ///
    /// # Errors
    /// Same UA-pool error as [`Self::rotate`].
    pub fn rotate_cas(
        &mut self,
        prev: &BTreeMap<String, Vec<String>>,
        expected_generation: u64,
        now: i64,
    ) -> Result<RotatedIdentity, String> {
        if zen_rotation_disabled(&self.rotation_env) {
            return Ok((
                lower_header_clone(prev),
                self.fingerprint_variant(),
                self.generation,
            ));
        }
        if expected_generation != self.generation {
            let identity = self.load(now);
            let variant = self.fingerprint_variant();
            let headers = self.headers_for(prev, &identity, now)?;
            return Ok((headers, variant, self.generation));
        }
        let current = self.load(now);
        let burned = current.session.clone();
        self.burned.clone_from(&burned);
        let identity = self.mint_rotated(&burned, now);
        let variant = self.rotation_count % 4;
        let headers = self.headers_for(prev, &identity, now)?;
        Ok((headers, variant, self.generation))
    }
}

/// Current unix time in millis.
#[must_use]
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Identity file path under a data dir.
#[must_use]
pub fn identity_file_in(dir: &Path) -> PathBuf {
    dir.join("zen-identity.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ua_and_rotation_env() {
        assert_eq!(open_code_ua(""), "opencode/latest/2.1.3/cli");
        assert_eq!(open_code_ua(" local/1/cli "), "opencode/local/1/cli");
        assert_eq!(
            zen_ua_for_count(4, "").expect("ua"),
            "opencode/latest/2.6.4/cli"
        );
        assert!(zen_ua_for_count(-1, "").is_err());
        assert!(zen_rotation_disabled(" OFF "));
        assert!(!zen_rotation_disabled("false"));
    }

    #[test]
    fn id_layout() {
        let id = session_id_at(
            1_767_225_600_000,
            1,
            &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13],
        );
        assert_eq!(id, "ses_4892557ffffe0123456789ABCD");
        assert_eq!(time_hex_from(0), "000000000000");
    }

    #[test]
    fn identity_file_round_trip() {
        let identity = ZenIdentity {
            session: "ses_a".to_string(),
            project: "proj_a".to_string(),
            parent: "ses_p".to_string(),
            rotated: true,
            supersedes: "ses_old".to_string(),
        };
        let text = identity.to_file_json();
        assert_eq!(ZenIdentity::from_file_json(&text), Some(identity));
        assert_eq!(
            ZenIdentity::from_file_json("{\"Session\":\"ses_x\",\"project\":\"p\"}")
                .map(|i| i.session),
            Some("ses_x".to_string())
        );
    }

    #[test]
    fn headers_burned_passthrough_discarded() {
        let dir = std::env::temp_dir().join(format!("zenid-test-{}", std::process::id()));
        let mut store = ZenIdentityStore::new(dir.clone());
        store.ua_env = String::new();
        store.rotation_env = String::new();
        store.random = RandomSource::Deterministic(7);
        store.cached = Some(ZenIdentity {
            session: "ses_rot".to_string(),
            project: "proj_rot".to_string(),
            parent: "ses_par".to_string(),
            rotated: true,
            supersedes: "ses_burned".to_string(),
        });
        store.last_check_ms = 1_000_000;
        store.burned = "ses_burned".to_string();
        store.rotation_count = 1;
        let mut caller = BTreeMap::new();
        caller.insert(
            "X-Opencode-Session".to_string(),
            vec!["ses_burned".to_string()],
        );
        caller.insert(
            "X-Opencode-Project".to_string(),
            vec!["proj_burned".to_string()],
        );
        let headers = store
            .opencode_headers(Some(&caller), false, 1_001_000)
            .expect("headers");
        assert_eq!(headers["x-opencode-session"], "ses_rot");
        assert_eq!(headers["x-opencode-project"], "proj_rot");
        assert_eq!(headers["User-Agent"], "opencode/latest/2.6.4/cli");
        let _ = std::fs::remove_dir_all(dir);
    }
}
