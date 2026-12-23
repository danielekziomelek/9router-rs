//! models.dev synced-catalog sync (pricing, modalities,
//! limits): cache load at
//! boot, background refresh off the request path, and the
//! `doctor` source/staleness line.
//!
//! Go `StartBackgroundCatalogSync`/`SyncModelCatalog`
//! (`internal/providers/catalog_sync.go` @ `82f140b`): first
//! sync 30s after boot, then every 24h, `ETag`/
//! `If-None-Match` with 304 keeping the snapshot, non-200
//! recorded as the last error, 50MiB body cap, 60s timeout,
//! cache at `<data_dir>/model-catalog.json`. The client is
//! the plain wreq pattern the Kilo catalog fetch uses, never
//! the Zen Bun-fingerprint client: models.dev is not a lane
//! upstream and must not see a lane identity.
//!
//! Divergences (ledger in `docs/PORTING.md`): cache file
//! mode 0600 (Go 0644); the `ETag` persists in the cache and
//! is restored at boot (JS-like; Go loses it on restart);
//! schema resync: a pre-modalities cache (prices present,
//! modalities/limits empty, no `schemaVersion` stamp)
//! resyncs promptly and unconditionally — its persisted
//! `ETag` is not sent, so a 304 cannot keep the empty
//! sections forever (JS gates `if-none-match` on
//! `fileVersion === CATALOG_VERSION`; Go never restores
//! the `ETag`). A successful sync stamps the current
//! schema; a failed heal keeps the old snapshot/stamp and
//! retries on the normal 24h cadence or next boot, never
//! in a loop. `ROUTER_CATALOG_SYNC=off` kill-switch (JS parity; the
//! seeded cache still loads and prices, only the background
//! refresh stops); failures retain the old snapshot and
//! persist `lastError` into the cache so `doctor` can label
//! it; a foreign cache section that cannot parse typed is
//! preserved verbatim across every rewrite (sync, failure,
//! 304) — never clobbered with empty maps; a successful
//! sync's typed modalities/limits supersede the raw
//! sections they replace.
//!
//! Keying honesty: seeds canonicalize `zen`/`oc` to
//! `opencode`, so synced prices the Zen lane via models.dev
//! `opencode` rows; `kilo`/`kc` canonicalize to `kilocode`,
//! which never reaches a models.dev `kilo` row (only
//! `kilo-gateway` maps there), so synced never prices the
//! Kilo lane. Go's keying gap, preserved exact; `doctor`
//! states it on every line rather than implying both lanes
//! are covered.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use router_core::pricing::{CatalogCache, SyncedPricing, format_rfc3339_ms};
use router_providers::zen_catalog::MODELS_DEV_URL;

/// Cache file name inside the data dir (Go/JS shared name).
pub const CACHE_FILE: &str = "model-catalog.json";
/// First background sync delay after boot (Go 30s).
pub const FIRST_SYNC_DELAY: Duration = Duration::from_secs(30);
/// First sync delay when the loaded cache is pre-schema:
/// heal promptly instead of waiting out the boot delay
/// (and never the 24h TTL). Once per boot; failures fall
/// back to the normal cadence.
pub const SCHEMA_RESYNC_DELAY: Duration = Duration::from_secs(2);
/// Refresh cadence after the first sync (Go 24h).
pub const SYNC_INTERVAL: Duration = Duration::from_hours(24);
/// Response body cap (Go 50MiB `LimitReader`; here an
/// over-cap body is a named error retaining the old
/// snapshot instead of a truncated decode failure).
pub const MAX_BODY_BYTES: usize = 50 << 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Live synced-pricing state: the snapshot pricing reads
/// clone (`Arc`, no map copy per turn) plus the sync
/// bookkeeping `doctor`/logs label.
#[derive(Debug, Clone)]
pub struct SyncedState {
    pub pricing: Arc<SyncedPricing>,
    pub last_sync: Option<String>,
    pub last_error: String,
    pub etag: Option<String>,
    pub schema_version: Option<u64>,
    pub rows: usize,
    pub malformed: usize,
    /// Foreign cache sections preserved verbatim across
    /// rewrites (see module docs); shared, never copied.
    pub models: Option<Arc<str>>,
    pub providers: Option<Arc<str>>,
    running: bool,
}

impl Default for SyncedState {
    fn default() -> Self {
        Self {
            pricing: SyncedPricing::empty_arc(),
            last_sync: None,
            last_error: String::new(),
            etag: None,
            schema_version: None,
            rows: 0,
            malformed: 0,
            models: None,
            providers: None,
            running: false,
        }
    }
}

impl SyncedState {
    fn from_cache(cache: CatalogCache) -> Self {
        let rows = cache.synced.rows();
        let malformed = cache.synced.malformed;
        let last_sync = cache.synced.synced_at_ms.map(format_rfc3339_ms);
        Self {
            pricing: Arc::new(cache.synced),
            last_sync,
            last_error: cache.last_error,
            etag: cache.etag,
            schema_version: cache.schema_version,
            rows,
            malformed,
            models: cache.models,
            providers: cache.providers,
            running: false,
        }
    }

    fn to_cache(&self) -> CatalogCache {
        CatalogCache {
            synced: (*self.pricing).clone(),
            etag: self.etag.clone(),
            schema_version: self.schema_version,
            last_error: self.last_error.clone(),
            models: self.models.clone(),
            providers: self.providers.clone(),
        }
    }
    /// Pre-schema cache (see
    /// `CatalogCache::needs_schema_resync`): the next sync
    /// must be unconditional and prompt.
    #[must_use]
    pub fn needs_schema_resync(&self) -> bool {
        self.to_cache().needs_schema_resync()
    }
}

/// Delay before the first background sync: prompt when
/// the boot cache is pre-schema, Go's 30s otherwise.
#[must_use]
pub fn first_sync_delay(synced: &Mutex<SyncedState>) -> Duration {
    match synced.lock() {
        Ok(state) if state.needs_schema_resync() => SCHEMA_RESYNC_DELAY,
        _ => FIRST_SYNC_DELAY,
    }
}

/// `ROUTER_CATALOG_SYNC=off` kill-switch (JS parity).
#[must_use]
pub fn sync_disabled() -> bool {
    std::env::var_os("ROUTER_CATALOG_SYNC").is_some_and(|value| value == "off")
}

#[must_use]
pub fn cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join(CACHE_FILE)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

/// Load the cache at boot. Absent is the normal first-run
/// state (static tables until the first sync); malformed is
/// a named warning and an empty snapshot, never a boot
/// failure and never a silent half-load.
#[must_use]
pub fn load_cache(data_dir: &Path) -> SyncedState {
    let path = cache_path(data_dir);
    let body = match std::fs::read(&path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return SyncedState::default();
        }
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "pricing catalog cache unreadable; static tables fallback"
            );
            return SyncedState {
                last_error: format!("cache unreadable: {error}"),
                ..SyncedState::default()
            };
        }
    };
    match CatalogCache::parse_cache(&body) {
        Ok(cache) => {
            let state = SyncedState::from_cache(cache);
            if state.needs_schema_resync() {
                tracing::warn!(
                    path = %path.display(),
                    rows = state.rows,
                    "pricing catalog cache is pre-schema (modalities/limits empty); unconditional resync scheduled"
                );
            }
            tracing::info!(
                path = %path.display(),
                rows = state.rows,
                malformed = state.malformed,
                last_sync = state.last_sync.as_deref().unwrap_or("unknown"),
                "pricing catalog cache loaded (models.dev)"
            );
            state
        }
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "pricing catalog cache malformed; static tables fallback"
            );
            SyncedState {
                last_error: format!("cache malformed: {error}"),
                ..SyncedState::default()
            }
        }
    }
}

/// Doctor line: source, cache path, syncedAt/staleness,
/// price/modality/limit rows, malformed dropped, last
/// error — with
/// absent/malformed/off states explicit. Read-only; the
/// cache file is the state (the server persists
/// `lastError` there), so doctor needs no running server.
#[must_use]
pub fn doctor_line(data_dir: &Path) -> String {
    doctor_line_at(data_dir, now_ms(), sync_disabled())
}

/// Stated on every doctor line: synced coverage is not
/// both lanes (see module docs).
const KEYING_NOTE: &str = "synced keying: Zen lane via opencode rows only; kc/kilocode never reaches models.dev kilo rows (Go gap preserved), Kilo lane priced by static tables/overlay";

fn doctor_line_at(data_dir: &Path, now_ms: i64, disabled: bool) -> String {
    format!(
        "{}; {KEYING_NOTE}",
        doctor_line_inner(data_dir, now_ms, disabled)
    )
}

fn doctor_line_inner(data_dir: &Path, now_ms: i64, disabled: bool) -> String {
    let path = cache_path(data_dir);
    let source = if disabled {
        "pricing catalog: models.dev sync off (ROUTER_CATALOG_SYNC=off)"
    } else {
        "pricing catalog: models.dev"
    };
    let body = match std::fs::read(&path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let tail = if disabled {
                "static tables only"
            } else {
                "static tables only; first sync 30s after serve, then 24h"
            };
            return format!("{source} cache absent at {} ({tail})", path.display());
        }
        Err(error) => {
            return format!(
                "{source} cache UNREADABLE at {}: {error} (static tables fallback)",
                path.display()
            );
        }
    };
    let cache = match CatalogCache::parse_cache(&body) {
        Ok(cache) => cache,
        Err(error) => {
            return format!(
                "{source} cache MALFORMED at {}: {error} (static tables fallback)",
                path.display()
            );
        }
    };
    let staleness = match cache.synced.synced_at_ms {
        Some(ms) => {
            let age_ms = now_ms - ms;
            if age_ms < 0 {
                format!(
                    "synced {} (future-dated by {}, stale)",
                    format_rfc3339_ms(ms),
                    format_age(-age_ms)
                )
            } else if age_ms > i64::try_from(SYNC_INTERVAL.as_millis()).unwrap_or(i64::MAX) {
                format!(
                    "synced {} (age {}, stale)",
                    format_rfc3339_ms(ms),
                    format_age(age_ms)
                )
            } else {
                format!(
                    "synced {} (age {}, fresh)",
                    format_rfc3339_ms(ms),
                    format_age(age_ms)
                )
            }
        }
        None => "syncedAt absent (staleness unknown, stale)".to_string(),
    };
    let last_error = if cache.last_error.is_empty() {
        "none".to_string()
    } else {
        cache.last_error.clone()
    };
    let schema = if cache.needs_schema_resync() {
        if disabled {
            " schema pre-modalities (modalities/limits empty; resync pending but sync off)"
        } else {
            " schema pre-modalities (modalities/limits empty; unconditional resync on serve)"
        }
    } else if cache.schema_version.is_some() {
        " schema current"
    } else {
        ""
    };
    format!(
        "{source} cache {} {staleness} rows {} modalities {} limits {} malformed {}{schema} last error: {last_error}",
        path.display(),
        cache.synced.rows(),
        cache.synced.modality_rows(),
        cache.synced.limit_rows(),
        cache.synced.malformed,
    )
}

fn format_age(age_ms: i64) -> String {
    let seconds = age_ms / 1000;
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else if seconds < 48 * 3600 {
        format!("{}h {}m", seconds / 3600, seconds % 3600 / 60)
    } else {
        format!("{}d {}h", seconds / 86_400, seconds % 86_400 / 3600)
    }
}

/// Atomic cache write, mode 0600: temp file in the same
/// directory, fsync, rename (Go `atomicfile` shape, tighter
/// mode).
fn write_cache_atomic(path: &Path, cache: &CatalogCache) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(cache.to_cache_json().as_bytes())?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn persist(state: &SyncedState, data_dir: &Path) {
    let path = cache_path(data_dir);
    if let Err(error) = write_cache_atomic(&path, &state.to_cache()) {
        // The in-memory snapshot is already live; a disk
        // failure must not fail the sync (Go parity).
        tracing::warn!(
            path = %path.display(),
            %error,
            "pricing catalog cache write failed"
        );
    }
}

/// One sync pass against models.dev. Failure retains the
/// old snapshot and records/persists the last error; the
/// caller (background loop) only logs.
pub async fn sync_once(synced: &Mutex<SyncedState>, data_dir: &Path) -> Result<(), String> {
    sync_once_at(synced, data_dir, MODELS_DEV_URL).await
}

async fn sync_once_at(
    synced: &Mutex<SyncedState>,
    data_dir: &Path,
    url: &str,
) -> Result<(), String> {
    let etag = {
        let mut state = synced.lock().map_err(|_| "synced state poisoned")?;
        if state.running {
            return Err("sync already in progress".to_string());
        }
        state.running = true;
        if state.needs_schema_resync() {
            // JS parity: only ask for a 304 when the file
            // schema is current; a pre-schema cache must
            // rebuild even if upstream is unchanged.
            tracing::info!(
                rows = state.rows,
                "pricing catalog schema resync: unconditional fetch (ETag withheld)"
            );
            None
        } else {
            state.etag.clone()
        }
    };
    let result = sync_inner(synced, data_dir, url, etag.as_deref()).await;
    if let Ok(mut state) = synced.lock() {
        state.running = false;
    }
    result
}

fn handle_not_modified(
    synced: &Mutex<SyncedState>,
    data_dir: &Path,
    fail: &impl Fn(String) -> String,
) -> Result<(), String> {
    let heal_pending = synced.lock().is_ok_and(|state| state.needs_schema_resync());
    if heal_pending {
        return Err(fail(
            "catalog sync 304 during schema resync; keeping previous snapshot".to_string(),
        ));
    }
    tracing::info!("pricing catalog not modified (304)");
    if let Ok(mut state) = synced.lock()
        && !state.last_error.is_empty()
    {
        state.last_error.clear();
        persist(&state, data_dir);
    }
    Ok(())
}

async fn sync_inner(
    synced: &Mutex<SyncedState>,
    data_dir: &Path,
    url: &str,
    etag: Option<&str>,
) -> Result<(), String> {
    let fail = |message: String| -> String {
        if let Ok(mut state) = synced.lock() {
            state.last_error.clone_from(&message);
            persist(&state, data_dir);
        }
        tracing::warn!(error = %message, "pricing catalog sync failed; keeping previous snapshot");
        message
    };
    let client = wreq::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| fail(format!("catalog client: {error}")))?;
    let mut request = client.get(url).header("user-agent", "9router-rs");
    if let Some(etag) = etag {
        request = request.header("if-none-match", etag);
    }
    let response = request
        .send()
        .await
        .map_err(|error| fail(format!("catalog request failed: {error}")))?;
    let status = response.status().as_u16();
    if status == 304 {
        return handle_not_modified(synced, data_dir, &fail);
    }
    if status != 200 {
        return Err(fail(format!("catalog sync non-200 status: {status}")));
    }
    let new_etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    // Body under the 50MiB cap: a declared content-length
    // over the cap refuses before reading, and the read
    // body is checked again (a chunked/lying length still
    // cannot publish an over-cap catalog). wreq's streaming
    // body needs its `stream` feature, which stays off to
    // keep the fingerprint client's surface unchanged. The
    // buffer moves into the parse task as-is, no copy, so
    // peak stays near body + price map.
    if let Some(length) = response.content_length()
        && length > MAX_BODY_BYTES as u64
    {
        return Err(fail(format!(
            "catalog body exceeds {}MiB cap",
            MAX_BODY_BYTES >> 20
        )));
    }
    let body = response
        .bytes()
        .await
        .map_err(|error| fail(format!("read catalog body: {error}")))?;
    if body.len() > MAX_BODY_BYTES {
        return Err(fail(format!(
            "catalog body exceeds {}MiB cap",
            MAX_BODY_BYTES >> 20
        )));
    }
    let synced_at = now_ms();
    let parsed =
        tokio::task::spawn_blocking(move || SyncedPricing::parse_models_dev(&body, synced_at))
            .await
            .map_err(|error| fail(format!("catalog parse task: {error}")))?
            .map_err(&fail)?;
    if let Ok(mut state) = synced.lock() {
        state.rows = parsed.rows();
        state.malformed = parsed.malformed;
        state.last_sync = Some(format_rfc3339_ms(synced_at));
        state.last_error.clear();
        // Go sets the ETag from the response even when the
        // header is absent (clearing it); keep that.
        state.etag = new_etag;
        state.schema_version = Some(CatalogCache::CURRENT_SCHEMA_VERSION);
        // Typed rows supersede any raw foreign section; an
        // aspect the new sync carries none of keeps the raw
        // section preserved (no-clobber).
        if !parsed.modalities.is_empty() {
            state.models = None;
        }
        if !parsed.limits.is_empty() {
            state.providers = None;
        }
        let modality_rows = parsed.modality_rows();
        let limit_rows = parsed.limit_rows();
        state.pricing = Arc::new(parsed);
        persist(&state, data_dir);
        tracing::info!(
            rows = state.rows,
            modality_rows,
            limit_rows,
            malformed = state.malformed,
            "pricing catalog synchronized (models.dev)"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("9router-synced-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn seeded_cache(synced_at_ms: i64) -> CatalogCache {
        CatalogCache {
            synced: SyncedPricing::parse_models_dev(
                br#"{"opencode":{"models":{"synced-only-x":{"cost":{"input":1.5,"output":2.5}}}}}"#,
                synced_at_ms,
            )
            .expect("parse"),
            etag: Some("\"v1\"".to_string()),
            last_error: String::new(),
            ..CatalogCache::default()
        }
    }

    #[test]
    fn doctor_states_are_explicit() {
        let dir = temp_dir("doctor");
        let now = 1_767_225_600_000;
        let absent = doctor_line_at(&dir, now, false);
        assert!(absent.contains("models.dev cache absent"), "{absent}");
        assert!(
            absent.contains("kc/kilocode never reaches models.dev kilo rows"),
            "{absent}"
        );
        assert!(absent.contains("static tables only"), "{absent}");
        let off_absent = doctor_line_at(&dir, now, true);
        assert!(
            off_absent.contains("sync off (ROUTER_CATALOG_SYNC=off)"),
            "{off_absent}"
        );

        write_cache_atomic(&cache_path(&dir), &seeded_cache(now - 2 * 3_600_000))
            .expect("write cache");
        let fresh = doctor_line_at(&dir, now, false);
        assert!(fresh.contains("age 2h 0m, fresh"), "{fresh}");
        // opencode expands to oc/opencode-acp/bridge keys.
        assert!(fresh.contains("rows 4"), "{fresh}");
        assert!(fresh.contains("malformed 0"), "{fresh}");
        assert!(fresh.contains("last error: none"), "{fresh}");
        let stale = doctor_line_at(&dir, now + 25 * 3_600_000, false);
        assert!(stale.contains("stale"), "{stale}");
        let off = doctor_line_at(&dir, now, true);
        assert!(off.contains("sync off"), "{off}");
        assert!(off.contains("rows 4"), "{off}");

        std::fs::write(cache_path(&dir), b"garbage{").expect("seed malformed");
        let malformed = doctor_line_at(&dir, now, false);
        assert!(malformed.contains("MALFORMED"), "{malformed}");
        assert!(malformed.contains("static tables fallback"), "{malformed}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_write_is_0600_and_loads() {
        let dir = temp_dir("mode");
        write_cache_atomic(&cache_path(&dir), &seeded_cache(1_767_225_600_000))
            .expect("write cache");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(cache_path(&dir))
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let state = load_cache(&dir);
        assert_eq!(state.rows, 4);
        assert_eq!(state.etag.as_deref(), Some("\"v1\""));
        assert!(state.pricing.lookup("opencode", "synced-only-x").is_some());
        // Malformed cache loads empty with a named error.
        std::fs::write(cache_path(&dir), b"nope").expect("seed malformed");
        let state = load_cache(&dir);
        assert_eq!(state.rows, 0);
        assert!(
            state.last_error.contains("malformed"),
            "{}",
            state.last_error
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One-shot HTTP server answering queued raw responses,
    /// recording request heads.
    fn serve_responses(responses: Vec<String>) -> (String, std::sync::Arc<Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let requests = std::sync::Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        std::thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut head = Vec::new();
                let mut byte = [0_u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => head.push(byte[0]),
                    }
                }
                recorded
                    .lock()
                    .expect("requests lock")
                    .push(String::from_utf8_lossy(&head).to_string());
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (format!("http://{addr}/api.json"), requests)
    }

    fn http_response(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn sync_success_etag_304_and_failure_retention() {
        let dir = temp_dir("sync");
        let body =
            r#"{"opencode":{"models":{"synced-only-x":{"cost":{"input":1.5,"output":2.5}}}}}"#;
        let (url, requests) = serve_responses(vec![
            http_response("200 OK", "etag: \"v1\"\r\n", body),
            http_response("304 Not Modified", "", ""),
            http_response("503 Service Unavailable", "", "down"),
            http_response("200 OK", "", "{bad json"),
        ]);
        let synced = Mutex::new(SyncedState::default());

        sync_once_at(&synced, &dir, &url).await.expect("first sync");
        {
            let state = synced.lock().expect("lock");
            assert_eq!(state.rows, 4);
            assert_eq!(state.etag.as_deref(), Some("\"v1\""));
            assert_eq!(state.last_error, "");
            assert!(state.pricing.lookup("oc", "synced-only-x").is_some());
        }
        // Cache persisted with the ETag for restart restore.
        let restored = load_cache(&dir);
        assert_eq!(restored.etag.as_deref(), Some("\"v1\""));
        assert_eq!(restored.rows, 4);

        sync_once_at(&synced, &dir, &url).await.expect("304 sync");
        assert_eq!(synced.lock().expect("lock").rows, 4);
        let heads = requests.lock().expect("requests").clone();
        assert!(
            heads[1].to_lowercase().contains("if-none-match: \"v1\""),
            "{}",
            heads[1]
        );

        // Non-200 and malformed body retain the snapshot and
        // persist the last error for doctor.
        let error = sync_once_at(&synced, &dir, &url).await.expect_err("503");
        assert!(error.contains("non-200 status: 503"), "{error}");
        assert_eq!(synced.lock().expect("lock").rows, 4);
        let error = sync_once_at(&synced, &dir, &url)
            .await
            .expect_err("bad json");
        assert!(error.contains("decode catalog json"), "{error}");
        let state = synced.lock().expect("lock");
        assert_eq!(state.rows, 4);
        assert!(state.pricing.lookup("oc", "synced-only-x").is_some());
        drop(state);
        let doctor = doctor_line_at(&dir, now_ms(), false);
        assert!(
            doctor.contains("last error: decode catalog json"),
            "{doctor}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn etag_restart_304_and_foreign_sections_survive_rewrites() {
        let dir = temp_dir("preserve");
        // Foreign (Go/JS-shaped) cache: populated
        // models/providers, persisted ETag, one price row.
        std::fs::write(
            cache_path(&dir),
            r#"{"etag":"\"v9\"","syncedAt":"2026-01-01T00:00:00Z",
                "models":{"synced-only-x":{"limit":{"context":128000}}},
                "providers":{"opencode":{"name":"OpenCode"}},
                "prices":{"opencode:synced-only-x":{"input":1.5,"output":2.5}}}"#,
        )
        .expect("seed foreign cache");
        // Restart: state comes only from the cache file.
        let synced = Mutex::new(load_cache(&dir));
        assert_eq!(synced.lock().expect("lock").etag.as_deref(), Some("\"v9\""));

        let body = r#"{"opencode":{"models":{"fresh-x":{"cost":{"input":9,"output":9}}}}}"#;
        let (url, requests) = serve_responses(vec![
            http_response("304 Not Modified", "", ""),
            http_response("200 OK", "etag: \"v10\"\r\n", body),
            http_response("503 Service Unavailable", "", "down"),
        ]);

        // Persisted ETag is sent after restart; 304 keeps rows.
        sync_once_at(&synced, &dir, &url)
            .await
            .expect("restart 304");
        let heads = requests.lock().expect("requests").clone();
        assert!(
            heads[0].to_lowercase().contains("if-none-match: \"v9\""),
            "{}",
            heads[0]
        );
        assert_eq!(synced.lock().expect("lock").rows, 1);

        // Pricing-only sync success must not clobber the
        // foreign models/providers sections.
        sync_once_at(&synced, &dir, &url).await.expect("sync 200");
        let text = std::fs::read_to_string(cache_path(&dir)).expect("cache text");
        assert!(
            text.contains(r#""models": {"synced-only-x":{"limit":{"context":128000}}}"#),
            "{text}"
        );
        assert!(
            text.contains(r#""providers": {"opencode":{"name":"OpenCode"}}"#),
            "{text}"
        );
        assert!(text.contains("fresh-x"), "{text}");

        // Failure persist (lastError) preserves them too.
        sync_once_at(&synced, &dir, &url).await.expect_err("503");
        let text = std::fs::read_to_string(cache_path(&dir)).expect("cache text");
        assert!(text.contains(r#""limit":{"context":128000}"#), "{text}");
        assert!(text.contains("lastError"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[tokio::test]
    async fn pre_schema_cache_heals_unconditionally() {
        let dir = temp_dir("heal");
        // Pricing-only-era cache: prices + ETag, empty
        // modalities/limits sections, no schema stamp.
        std::fs::write(
            cache_path(&dir),
            r#"{"etag":"\"v1\"","syncedAt":"2026-01-01T00:00:00Z","models":{},"providers":{},
                "prices":{"opencode:synced-only-x":{"input":1.5,"output":2.5}}}"#,
        )
        .expect("seed pre-schema cache");
        let synced = Mutex::new(load_cache(&dir));
        assert!(synced.lock().expect("lock").needs_schema_resync());
        assert_eq!(first_sync_delay(&synced), SCHEMA_RESYNC_DELAY);
        let doctor = doctor_line_at(&dir, now_ms(), false);
        assert!(doctor.contains("schema pre-modalities"), "{doctor}");
        assert!(doctor.contains("unconditional resync on serve"), "{doctor}");
        let doctor_off = doctor_line_at(&dir, now_ms(), true);
        assert!(
            doctor_off.contains("resync pending but sync off"),
            "{doctor_off}"
        );

        let body = r#"{"opencode":{"models":{"synced-only-x":{"modalities":{"input":["text","image"]},"limit":{"context":262144,"output":131072},"cost":{"input":1.5,"output":2.5}}}}}"#;
        let (url, requests) = serve_responses(vec![
            http_response("200 OK", "etag: \"v2\"\r\n", body),
            http_response("304 Not Modified", "", ""),
        ]);
        sync_once_at(&synced, &dir, &url).await.expect("heal sync");
        {
            let state = synced.lock().expect("lock");
            assert!(!state.needs_schema_resync());
            assert_eq!(
                state.schema_version,
                Some(CatalogCache::CURRENT_SCHEMA_VERSION)
            );
            assert!(state.pricing.modality_rows() > 0);
            assert!(state.pricing.limit_rows() > 0);
            assert!(state.pricing.lookup("opencode", "synced-only-x").is_some());
        }
        // ETag withheld on the heal fetch despite the
        // persisted one; sent again once current (304 ok).
        let heads = requests.lock().expect("requests").clone();
        assert!(
            !heads[0].to_lowercase().contains("if-none-match"),
            "{}",
            heads[0]
        );
        assert_eq!(first_sync_delay(&synced), FIRST_SYNC_DELAY);
        sync_once_at(&synced, &dir, &url)
            .await
            .expect("304 after heal");
        let heads = requests.lock().expect("requests").clone();
        assert!(
            heads[1].to_lowercase().contains("if-none-match: \"v2\""),
            "{}",
            heads[1]
        );
        // Restart from the healed cache: current, no resync.
        let restored = load_cache(&dir);
        assert!(!restored.needs_schema_resync());
        assert!(restored.pricing.modality_rows() > 0);
        let doctor = doctor_line_at(&dir, now_ms(), false);
        assert!(doctor.contains("schema current"), "{doctor}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pre_schema_heal_failure_keeps_pricing_and_stamp_absent() {
        let dir = temp_dir("heal-fail");
        std::fs::write(
            cache_path(&dir),
            r#"{"etag":"\"v1\"","syncedAt":"2026-01-01T00:00:00Z","models":{},"providers":{},
                "prices":{"opencode:synced-only-x":{"input":1.5,"output":2.5}}}"#,
        )
        .expect("seed pre-schema cache");
        let synced = Mutex::new(load_cache(&dir));
        assert!(synced.lock().expect("lock").needs_schema_resync());
        let (url, requests) = serve_responses(vec![
            http_response("503 Service Unavailable", "", "down"),
            http_response("304 Not Modified", "", ""),
        ]);
        // Failure: old pricing kept, no stamp written,
        // still heal-pending
        // for the next cadence/boot (no in-process loop:
        // the loop only calls once per interval).
        sync_once_at(&synced, &dir, &url).await.expect_err("503");
        {
            let state = synced.lock().expect("lock");
            assert!(state.needs_schema_resync());
            assert_eq!(state.schema_version, None);
            assert!(state.pricing.lookup("opencode", "synced-only-x").is_some());
        }
        let text = std::fs::read_to_string(cache_path(&dir)).expect("cache text");
        assert!(text.contains("synced-only-x"), "{text}");
        assert!(!text.contains("schemaVersion"), "{text}");
        assert!(text.contains("lastError"), "{text}");
        // Unsolicited 304 during heal is a named failure,
        // never a silent keep-empty.
        let error = sync_once_at(&synced, &dir, &url).await.expect_err("304");
        assert!(error.contains("304 during schema resync"), "{error}");
        let heads = requests.lock().expect("requests").clone();
        assert!(
            heads
                .iter()
                .all(|head| !head.to_lowercase().contains("if-none-match")),
            "{heads:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
