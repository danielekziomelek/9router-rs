//! HTTP surface: OpenAI/Anthropic-compatible API plus management routes.
//!
//! The Zen and Kilo free lanes are live here: `/v1/models` (catalog
//! fetch with seed fallback), `/v1/chat/completions` (attempt build
//! and executor rotation over the Bun-fingerprint client,
//! responses-wire replies decoded back to chat, streamed replies
//! through the injected-tool-call filter) and `/v1/messages`
//! (Anthropic request lowered to chat, reply raised back through
//! the Anthropic translator/encoder). Upstream bodies are buffered
//! whole, then translated on a blocking thread; the translation
//! itself is the recorded translator sub-unit B behavior.
//!
//! Dashboard reads (`/health`, `/bansos-go/status|usage|events|
//! config|logs|doctor|relay`) are [`dashboard`] over the
//! [`activity`] store; completed forwards record activity there.
//! The dashboard SPA itself is the vendored 9router-go `web/`
//! bundle served by [`web_ui`] (embedded when `web/dist` exists
//! at compile time, placeholder otherwise).

use std::collections::{BTreeMap, BTreeSet};

pub mod activity;
pub mod dashboard;
pub mod dashboard_api;
pub mod dashboard_models;
pub mod dashboard_usage;
pub mod dashboard_writes;
pub mod failover;
pub mod web_ui;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::body::Body;
use axum::extract::Path;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use router_core::Config;
use router_providers::kilo::{
    KILO_CATALOG_URL, KILO_CHAT_URL, KiloConfig, KiloPacer, kilo_classify_catalog,
};
use router_providers::zen_catalog::{
    MODELS_DEV_URL, ModelDef, ZEN_INFERENCE_URL, ZEN_MODELS_URL, zen_seed_models,
};
use router_providers::zen_executor::clamp_max_tokens;
use router_providers::zen_executor::{
    attempt_plan, classify_catalog_fetch, client_error, execute_zen, parse_request_body,
    retry_headers,
};
use router_providers::zen_identity::{ZenIdentityStore, now_ms, zen_rotation_disabled};
use serde_json::{Value, json};
use tower_http::trace::TraceLayer;

struct AppState {
    store: tokio::sync::Mutex<ZenIdentityStore>,
    catalog: Mutex<Option<Vec<ModelDef>>>,
    catalog_ready: AtomicBool,
    catalog_refreshing: AtomicBool,
    kilo_config: KiloConfig,
    kilo_pacer: tokio::sync::Mutex<KiloPacer>,
    /// Live stored config; dashboard writes replace it and
    /// persist `config.json`, so combo/settings changes apply
    /// without a restart.
    stored: Mutex<router_core::config_store::StoredConfig>,
    /// Console log filter level set from the dashboard
    /// (`None` = derive from `RUST_LOG`).
    console_level: Mutex<Option<String>>,
    /// Console clear epoch: bumped on clear so SSE streams
    /// emit Go's `{"type":"clear"}` frame.
    console_clear_epoch: Mutex<u64>,
    cooldowns: Mutex<failover::Cooldowns>,
    config_invalid: bool,
    config_file: std::path::PathBuf,
    data_dir: std::path::PathBuf,
    bind: std::net::SocketAddr,
    port_flag: bool,
    bind_flag: bool,
    started_at: std::time::Instant,
    activity: Mutex<activity::ActivityStore>,
}

/// Clone of the live stored config (dashboard writes swap
/// it under the lock; readers take a snapshot).
fn stored_snapshot(state: &AppState) -> router_core::config_store::StoredConfig {
    state.stored.lock().map_or_else(
        |_| router_core::config_store::default_config(),
        |g| g.clone(),
    )
}

/// Build the application router.
#[allow(clippy::too_many_lines)] // route table
pub fn app(config: &Config) -> Router {
    // Kilo key/models: env wins, stored config file is the
    // fallback (same precedence as bind/port).
    let env = |key: &str| std::env::var(key).ok();
    let kilo_key = env("ROUTER_KILO_API_KEY").or_else(|| {
        (!config.stored.kilo_api_key.is_empty()).then(|| config.stored.kilo_api_key.clone())
    });
    let kilo_models = env("ROUTER_KILO_MODELS").or_else(|| {
        (!config.stored.kilo_models.is_empty()).then(|| config.stored.kilo_models.join(","))
    });
    let kilo_config = KiloConfig::resolve(
        "",
        &[],
        kilo_key.as_deref(),
        kilo_models.as_deref(),
        env("ROUTER_KILO_FREE_PACE_MS").as_deref(),
    );
    let state = std::sync::Arc::new(AppState {
        store: tokio::sync::Mutex::new(ZenIdentityStore::new(config.data_dir.clone())),
        catalog: Mutex::new(None),
        kilo_pacer: tokio::sync::Mutex::new(KiloPacer::new(kilo_config.pace_ms)),
        kilo_config,
        stored: Mutex::new(config.stored.clone()),
        console_level: Mutex::new(None),
        console_clear_epoch: Mutex::new(0),
        cooldowns: Mutex::new(failover::Cooldowns::new()),
        config_invalid: config.config_invalid,
        config_file: router_core::config_store::config_file(&config.data_dir),
        data_dir: config.data_dir.clone(),
        bind: config.bind,
        port_flag: config.port_flag,
        bind_flag: config.bind_flag,
        started_at: std::time::Instant::now(),
        catalog_ready: AtomicBool::new(false),
        catalog_refreshing: AtomicBool::new(false),
        activity: Mutex::new(activity::ActivityStore::open(&config.data_dir)),
    });
    // Dashboard reads keep the bansos `/bansos-go/*` prefix for
    // parity; trailing-slash variants match the original's
    // trim-trailing-slash routing. Health/status accept
    // GET/POST/PUT there, the rest are GET-only reads.
    let mut router = Router::new()
        .route("/healthz", get(healthz))
        .route("/api/providers", get(providers));
    for path in ["/health", "/health/"] {
        router = router.route(path, get(health).post(health).put(health));
    }
    for path in ["/bansos-go/status", "/bansos-go/status/"] {
        router = router.route(path, get(status).post(status).put(status));
    }
    router = router
        .route("/bansos-go/usage", get(usage))
        .route("/bansos-go/usage/", get(usage))
        .route("/bansos-go/events", get(events))
        .route("/bansos-go/events/", get(events))
        .route("/bansos-go/config", get(dashboard_config))
        .route("/bansos-go/config/", get(dashboard_config))
        .route("/bansos-go/logs", get(dashboard_logs))
        .route("/bansos-go/logs/", get(dashboard_logs))
        .route("/bansos-go/doctor", get(dashboard_doctor))
        .route("/bansos-go/doctor/", get(dashboard_doctor))
        .route("/bansos-go/relay", get(dashboard_relay))
        .route("/bansos-go/relay/", get(dashboard_relay));
    router = dashboard_api_routes(router);
    router = router
        .route("/api/settings/require-login", get(require_login))
        .route("/api/auth/status", get(auth_status))
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/messages", post(messages))
        .route("/v1/responses", post(responses))
        .route("/responses", post(responses));
    // Dashboard SPA pages + assets (9router-go router.go route
    // set; auth off, so /dashboard is not login-gated here).
    for path in [
        "/",
        "/login",
        "/callback",
        "/dashboard",
        "/media",
        "/connections",
        "/add",
        "/combos",
        "/analytics",
        "/terminal",
        "/keys",
        "/settings",
        "/providers",
        "/usage",
        "/quota",
        "/favicon.ico",
        "/favicon.svg",
        "/logo.svg",
        "/icons.svg",
        "/sw.js",
        "/manifest.webmanifest",
        "/manifest.json",
    ] {
        router = router.route(path, get(web_ui::serve));
    }
    for path in [
        "/dashboard/{*rest}",
        "/media-providers/{*rest}",
        "/assets/{*rest}",
        "/providers/{*rest}",
        "/icons/{*rest}",
    ] {
        router = router.route(path, get(web_ui::serve));
    }
    router.layer(TraceLayer::new_for_http()).with_state(state)
}

/// Dashboard core `/api` read routes, trailing-slash
/// variants included like the bansos reads.
#[allow(clippy::too_many_lines)] // route table
fn dashboard_api_routes(
    router: Router<std::sync::Arc<AppState>>,
) -> Router<std::sync::Arc<AppState>> {
    router
        .route(
            "/api/settings",
            get(api_settings)
                .put(api_settings_write)
                .patch(api_settings_write),
        )
        .route(
            "/api/settings/",
            get(api_settings)
                .put(api_settings_write)
                .patch(api_settings_write),
        )
        .route("/api/connections", get(api_connections))
        .route("/api/connections/", get(api_connections))
        .route("/api/providers/catalog", get(api_providers_catalog))
        .route("/api/providers/catalog/", get(api_providers_catalog))
        .route("/api/providers/client", get(api_providers_client))
        .route("/api/providers/client/", get(api_providers_client))
        .route("/api/providers/suggested-models", get(api_suggested_models))
        .route(
            "/api/providers/suggested-models/",
            get(api_suggested_models),
        )
        .route("/api/combos", get(api_combos).post(api_combo_create))
        .route("/api/combos/", get(api_combos).post(api_combo_create))
        .route("/api/combos/reconcile", post(api_combo_reconcile))
        .route(
            "/api/combos/{id}",
            put(api_combo_update).delete(api_combo_delete),
        )
        .route("/api/combos/{id}/smart/preview", post(api_combo_preview))
        .route("/api/combos/{id}/smart/load", post(api_combo_load))
        .route("/api/playground/chat", post(api_playground_chat))
        .route("/api/system/restart", post(api_system_restart))
        .route("/api/provider-nodes", get(api_provider_nodes))
        .route("/api/provider-nodes/", get(api_provider_nodes))
        .route("/api/keys", get(api_keys))
        .route("/api/keys/", get(api_keys))
        .route("/api/notifications", get(api_notifications))
        .route("/api/notifications/", get(api_notifications))
        .route("/api/version", get(api_version))
        .route("/api/version/", get(api_version))
        .route("/api/health", get(api_health))
        .route("/api/health/", get(api_health))
        .route("/api/usage/stats", get(api_usage_stats))
        .route("/api/usage/stats/", get(api_usage_stats))
        .route("/api/usage/chart", get(api_usage_chart))
        .route("/api/usage/chart/", get(api_usage_chart))
        .route("/api/usage/dashboard", get(api_usage_dashboard))
        .route("/api/usage/dashboard/", get(api_usage_dashboard))
        .route("/api/usage/api-keys", get(api_usage_api_keys))
        .route("/api/usage/api-keys/", get(api_usage_api_keys))
        .route("/api/usage/request-details", get(api_request_details))
        .route("/api/usage/request-details/", get(api_request_details))
        .route("/api/usage/request-details/{id}", get(api_request_detail))
        .route("/api/usage/stream", get(api_usage_stream))
        .route("/api/usage/{connection_id}", get(api_connection_usage))
        .route("/api/cache", get(api_cache).delete(api_cache_delete))
        .route("/api/cache/", get(api_cache).delete(api_cache_delete))
        .route(
            "/api/cache/entries",
            get(api_cache_entries).delete(api_cache_entry_delete),
        )
        .route(
            "/api/cache/entries/",
            get(api_cache_entries).delete(api_cache_entry_delete),
        )
        .route("/api/analytics/compression", get(api_compression))
        .route("/api/analytics/compression/", get(api_compression))
        .route("/api/models", get(api_models_list))
        .route("/api/models/", get(api_models_list))
        .route("/api/models/inventory", get(api_models_inventory))
        .route("/api/models/inventory/", get(api_models_inventory))
        .route("/api/models/routable", get(api_models_routable))
        .route("/api/models/routable/", get(api_models_routable))
        .route("/api/models/meta", get(api_models_meta))
        .route("/api/models/meta/", get(api_models_meta))
        .route("/api/models/disabled", get(api_models_disabled))
        .route("/api/models/disabled/", get(api_models_disabled))
        .route(
            "/api/models/disabled/{provider}",
            put(api_models_disabled_write),
        )
        .route("/api/models/auto-disable", post(api_models_auto_disable))
        .route(
            "/api/models/alias",
            get(api_models_alias)
                .put(api_models_alias_write)
                .delete(api_models_alias_delete),
        )
        .route(
            "/api/models/alias/",
            get(api_models_alias)
                .put(api_models_alias_write)
                .delete(api_models_alias_delete),
        )
        .route(
            "/api/models/custom",
            get(api_models_custom).post(api_models_custom_write),
        )
        .route(
            "/api/models/custom/",
            get(api_models_custom).post(api_models_custom_write),
        )
        .route("/api/models/custom/{key}", delete(api_models_custom_delete))
        .route(
            "/api/providers/{provider}/models",
            delete(api_provider_models_delete),
        )
        .route("/api/models/deprecations", get(api_models_deprecations))
        .route("/api/models/deprecations/", get(api_models_deprecations))
        .route(
            "/api/models/health",
            get(api_models_health).put(api_models_health_write),
        )
        .route(
            "/api/models/health/",
            get(api_models_health).put(api_models_health_write),
        )
        .route("/api/models/caps", get(api_models_caps))
        .route("/api/models/caps/", get(api_models_caps))
        .route("/api/models/route-check", get(api_models_route_check))
        .route("/api/models/route-check/", get(api_models_route_check))
        .route(
            "/api/translator/console-logs",
            get(api_console_logs).delete(api_console_clear),
        )
        .route(
            "/api/translator/console-logs/",
            get(api_console_logs).delete(api_console_clear),
        )
        .route(
            "/api/translator/console-logs/level",
            get(api_console_level).put(api_console_level_write),
        )
        .route(
            "/api/translator/console-logs/stream",
            get(api_console_stream),
        )
        .route("/api/model-breakers", get(api_model_breakers))
        .route("/api/model-breakers/", get(api_model_breakers))
        .route("/api/model-breakers/reset", post(api_breakers_reset_all))
        .route(
            "/api/model-breakers/{provider}/{model}/reset",
            post(api_breaker_reset),
        )
    // Dashboard boot contract: auth is off (requireLogin
    // false), so the SPA opens straight in.
}

async fn healthz() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "name": "9router-rs",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn require_login() -> Json<Value> {
    Json(json!({
        "requireLogin": false,
        "authenticated": true,
        "tunnelDashboardAccess": false,
    }))
}

async fn auth_status() -> Json<Value> {
    Json(json!({
        "requireLogin": false,
        "hasPassword": false,
        "authenticated": true,
    }))
}

async fn providers(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    // Stored config summary; the Kilo API key itself never leaves
    // the process, only whether one is set.
    let mut config = serde_json::to_value(stored_snapshot(&state)).unwrap_or_else(|_| json!({}));
    if let Some(object) = config.as_object_mut() {
        object.remove("kiloApiKey");
        // Local upstream entries carry their own keys; strip
        // them too, keeping the route/shape otherwise.
        if let Some(upstreams) = object
            .get_mut("localUpstreams")
            .and_then(Value::as_array_mut)
        {
            for upstream in upstreams.iter_mut().filter_map(Value::as_object_mut) {
                upstream.remove("apiKey");
            }
        }
        object.insert(
            "kiloApiKeySet".to_string(),
            json!(!stored_snapshot(&state).kilo_api_key.is_empty()),
        );
        object.insert("invalid".to_string(), json!(state.config_invalid));
        object.insert(
            "file".to_string(),
            json!(state.config_file.display().to_string()),
        );
    }
    Json(json!({
        "providers": router_providers::descriptors(),
        "config": config,
    }))
}

// ---------- dashboard reads (dashboard module) ----------

fn uptime_seconds(state: &AppState) -> i64 {
    i64::try_from(state.started_at.elapsed().as_secs()).unwrap_or(i64::MAX)
}

/// Catalog snapshot for dashboard reads: the cached live
/// catalog, else the Zen seed (the original serves its seeded
/// catalog before the first refresh; health never fetches).
fn catalog_snapshot(state: &AppState) -> Vec<ModelDef> {
    state
        .catalog
        .lock()
        .ok()
        .and_then(|cached| cached.clone())
        .unwrap_or_else(zen_seed_models)
}

fn relay_visible(state: &AppState) -> dashboard::RelayState {
    let content = std::fs::read(state.data_dir.join("relay-state.json")).ok();
    dashboard::visible_relay(
        dashboard::parse_relay_state(content.as_deref()),
        &stored_snapshot(state).security,
    )
}

async fn health(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    Json(dashboard::health_view(
        uptime_seconds(&state),
        &catalog_snapshot(&state),
        state.catalog_ready.load(Ordering::Relaxed),
        state.catalog_refreshing.load(Ordering::Relaxed),
        &relay_visible(&state),
        &stored_snapshot(&state).security,
    ))
}

async fn status(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    Json(dashboard::status_view(
        env!("CARGO_PKG_VERSION"),
        uptime_seconds(&state),
        i64::from(state.bind.port()),
        &catalog_snapshot(&state),
        &relay_visible(&state),
        &stored_snapshot(&state).security,
    ))
}

async fn usage(State(state): State<std::sync::Arc<AppState>>, uri: axum::http::Uri) -> Json<Value> {
    let view = state.activity.lock().map_or_else(
        |_| json!({}),
        |store| dashboard::usage_view(&store, uri.query(), now_ms()),
    );
    Json(view)
}

async fn events(
    State(state): State<std::sync::Arc<AppState>>,
    uri: axum::http::Uri,
) -> Json<Value> {
    let view = state.activity.lock().map_or_else(
        |_| json!({ "events": [], "inFlight": [] }),
        |mut store| dashboard::events_view(&mut store, uri.query(), now_ms()),
    );
    Json(view)
}

/// Peer address: `ConnectInfo` over a socket, `None`
/// in-process. Admin reads are loopback-only with the
/// original's 403; a missing peer fails closed.
#[derive(Clone, Copy)]
struct PeerAddr(Option<std::net::SocketAddr>);

impl<S> axum::extract::FromRequestParts<S> for PeerAddr
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    #[allow(clippy::unused_async_trait_impl)] // trait shape
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(
            parts
                .extensions
                .get::<ConnectInfo<std::net::SocketAddr>>()
                .map(|ConnectInfo(addr)| *addr),
        ))
    }
}

fn admin_guard(peer: PeerAddr) -> Result<(), Response> {
    let allowed = peer
        .0
        .is_some_and(|addr| dashboard::is_loopback_host(&addr.ip().to_string()));
    if allowed {
        Ok(())
    } else {
        Err(reply_response(
            403,
            Some("application/json"),
            dashboard::err_body(dashboard::ADMIN_FORBIDDEN_MESSAGE)
                .to_string()
                .into_bytes(),
        ))
    }
}

async fn dashboard_config(
    State(state): State<std::sync::Arc<AppState>>,
    peer: PeerAddr,
) -> Response {
    if let Err(response) = admin_guard(peer) {
        return response;
    }
    let content = std::fs::read(&state.config_file).ok();
    let (saved, invalid) = router_core::config_store::load_from_bytes(content.as_deref());
    let path = state.config_file.display().to_string();
    let warnings = router_core::config_store::load_config_warnings(&path, content.as_deref());
    // Running settings: stored config with the effective
    // bind/port this process actually serves.
    let mut running = stored_snapshot(&state);
    running.port = i64::from(state.bind.port());
    running.bind = state.bind.ip().to_string();
    let view = dashboard::config_view(&dashboard::ConfigViewInput {
        path: &path,
        exists: state.config_file.exists(),
        invalid,
        warnings,
        saved: &saved,
        running: &running,
        upstreams: vec!["zen".to_string(), "kilo".to_string()],
        port_flag: state.port_flag,
        bind_flag: state.bind_flag,
        unsafe_allow_non_loopback: false,
        can_restart: false,
    });
    reply_response(200, Some("application/json"), view.to_string().into_bytes())
}

async fn dashboard_logs(
    State(state): State<std::sync::Arc<AppState>>,
    peer: PeerAddr,
    uri: axum::http::Uri,
) -> Response {
    if let Err(response) = admin_guard(peer) {
        return response;
    }
    // Our daemon log (`start --bg`); the original tails
    // `logs/bansosd.log` under its state dir.
    let file = state.data_dir.join("9router-rs.log");
    let tail = read_tail(&file, 512 * 1024);
    let view = dashboard::logs_view(
        &file.display().to_string(),
        tail.as_ref()
            .map(|(buf, truncated)| (buf.as_slice(), *truncated)),
        uri.query(),
    );
    reply_response(200, Some("application/json"), view.to_string().into_bytes())
}

/// Last `cap` bytes of a file plus whether it was longer
/// (`tailLines` reads at most the final 512KiB).
fn read_tail(file: &std::path::Path, cap: u64) -> Option<(Vec<u8>, bool)> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut handle = std::fs::File::open(file).ok()?;
    let size = handle.metadata().ok()?.len();
    let start = size.saturating_sub(cap);
    handle.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    handle.read_to_end(&mut buf).ok()?;
    Some((buf, start > 0))
}

async fn dashboard_doctor(
    State(state): State<std::sync::Arc<AppState>>,
    peer: PeerAddr,
) -> Response {
    if let Err(response) = admin_guard(peer) {
        return response;
    }
    let content = std::fs::read(&state.config_file).ok();
    let warnings = router_core::config_store::load_config_warnings(
        &state.config_file.display().to_string(),
        content.as_deref(),
    );
    let view = dashboard::doctor_view(
        env!("CARGO_PKG_VERSION"),
        &warnings,
        &stored_snapshot(&state).security,
    );
    reply_response(200, Some("application/json"), view.to_string().into_bytes())
}

async fn dashboard_relay(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let content = std::fs::read(state.data_dir.join("relay-state.json")).ok();
    Json(dashboard::relay_view(
        content.as_deref(),
        &stored_snapshot(&state).security,
    ))
}

// ---------- dashboard core /api reads (dashboard_api) ----------

/// Stored config re-read from disk for freshness (like
/// `dashboard_config`); the in-memory copy stands in when no
/// file exists yet.
fn fresh_stored(state: &AppState) -> router_core::config_store::StoredConfig {
    match std::fs::read(&state.config_file) {
        Ok(content) => router_core::config_store::load_from_bytes(Some(&content)).0,
        Err(_) => stored_snapshot(state),
    }
}

/// The raw top-level config map (`StoredConfig.raw` bytes
/// parsed back); unparseable members drop.
fn raw_config_map(
    stored: &router_core::config_store::StoredConfig,
) -> serde_json::Map<String, Value> {
    stored
        .raw
        .as_ref()
        .map_or_else(serde_json::Map::new, |raw| {
            raw.iter()
                .filter_map(|(key, bytes)| {
                    serde_json::from_slice::<Value>(bytes)
                        .ok()
                        .map(|value| (key.clone(), value))
                })
                .collect()
        })
}

/// Catalog ids per lane for the synthetic connections: Zen
/// from the snapshot (seed before first refresh), Kilo once
/// its catalog has been fetched (empty until then).
fn lane_model_ids(state: &AppState) -> (Vec<String>, Vec<String>) {
    let catalog = catalog_snapshot(state);
    let ids = |source: &str| {
        catalog
            .iter()
            .filter(|model| model.source == source)
            .map(|model| model.id.clone())
            .collect()
    };
    (ids("zen"), ids("kilo"))
}

async fn api_settings(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let stored = fresh_stored(&state);
    Json(dashboard_api::settings_view(
        &raw_config_map(&stored),
        &stored.plugins,
    ))
}

async fn api_connections(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let (zen_ids, kilo_ids) = lane_model_ids(&state);
    Json(dashboard_api::connections_view(
        &zen_ids,
        &kilo_ids,
        now_ms(),
    ))
}

async fn api_providers_catalog() -> Json<Value> {
    Json(dashboard_api::catalog_view())
}

async fn api_providers_client(
    State(state): State<std::sync::Arc<AppState>>,
    uri: axum::http::Uri,
) -> Json<Value> {
    let query = uri.query();
    let get = |key: &str| dashboard::query_get(query, key);
    let (provider, account_status, sort, page, page_size) = (
        get("provider"),
        get("accountStatus"),
        get("sort"),
        get("page"),
        get("pageSize"),
    );
    let (zen_ids, kilo_ids) = lane_model_ids(&state);
    Json(dashboard_api::providers_client_view(
        &zen_ids,
        &kilo_ids,
        &dashboard_api::ClientQuery {
            provider: &provider,
            account_status: &account_status,
            sort: &sort,
            page: &page,
            page_size: &page_size,
        },
        now_ms(),
    ))
}

/// Suggested free models for a catalog entry's fetcher. Only
/// the two advertised URL+type pairs fetch (exact-match
/// allowlist, see `dashboard_api::suggested_target`); any
/// fetch/parse failure answers `200 {data: []}` like Go.
async fn api_suggested_models(uri: axum::http::Uri) -> Response {
    let url = dashboard::query_get(uri.query(), "url");
    let filter_type = dashboard::query_get(uri.query(), "type");
    if url.is_empty() || filter_type.is_empty() {
        return reply_response(
            400,
            Some("application/json"),
            dashboard_api::error_view("Missing url or type")
                .to_string()
                .into_bytes(),
        );
    }
    let Some(filter) = dashboard_api::suggested_target(&url, &filter_type) else {
        // A known type on a foreign URL is still never
        // fetched; Go would fetch any public URL, this
        // router only its own two catalogs.
        let message = if matches!(filter_type.as_str(), "opencode-free" | "openrouter-free") {
            None
        } else {
            Some("Unknown filter type")
        };
        return match message {
            Some(message) => reply_response(
                400,
                Some("application/json"),
                dashboard_api::error_view(message).to_string().into_bytes(),
            ),
            None => Json(json!({ "data": [] })).into_response(),
        };
    };
    let models = fetch_suggested_models(&url).await;
    let data = match filter {
        dashboard_api::SuggestedFilter::OpencodeFree => {
            dashboard_api::filter_opencode_free(&models)
        }
        dashboard_api::SuggestedFilter::OpenRouterFree => {
            dashboard_api::filter_openrouter_free(&models)
        }
    };
    Json(json!({ "data": data })).into_response()
}

async fn fetch_suggested_models(url: &str) -> Vec<Value> {
    // Plain client, same pattern as the Kilo catalog fetch.
    let Ok(client) = wreq::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
    else {
        return Vec::new();
    };
    let Ok(response) = client
        .get(url)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
    else {
        return Vec::new();
    };
    if response.status().as_u16() >= 400 {
        return Vec::new();
    }
    let Ok(body) = response.bytes().await else {
        return Vec::new();
    };
    if body.len() > 32 * 1024 * 1024 {
        return Vec::new();
    }
    serde_json::from_slice::<Value>(&body).map_or_else(
        |_| Vec::new(),
        |payload| dashboard_api::suggested_models_from_payload(&payload),
    )
}

async fn api_combos(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let stored = fresh_stored(&state);
    Json(dashboard_api::combos_view(
        &stored.combos,
        &raw_config_map(&stored),
    ))
}

async fn api_provider_nodes() -> Json<Value> {
    Json(json!({ "nodes": [] }))
}

async fn api_keys() -> Json<Value> {
    Json(json!([]))
}

async fn api_notifications() -> Json<Value> {
    // `?unread=1` answers the same empty shape.
    Json(json!({ "events": [], "unread": 0 }))
}

async fn api_version() -> Json<Value> {
    Json(dashboard_api::version_view(
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        now_ms(),
    ))
}

async fn api_health() -> Json<Value> {
    Json(dashboard_api::api_health_view())
}

// ---------- dashboard writes (dashboard_writes) ----------

/// Persist the raw config map to `config.json` atomically
/// (tmp + rename, 0600 like the recorded atomic write) and
/// swap the live stored config so writes apply without a
/// restart. Returns Go's 500 shape on failure.
fn persist_raw(state: &AppState, raw: &serde_json::Map<String, Value>) -> Result<(), Response> {
    let body = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(raw.clone()))
            .unwrap_or_else(|_| "{}".to_string())
    );
    let tmp = state.config_file.with_extension("json.tmp");
    let write = (|| -> std::io::Result<()> {
        if let Some(parent) = state.config_file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&tmp, body.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, &state.config_file)
    })();
    if let Err(err) = write {
        return Err(reply_response(
            500,
            Some("application/json"),
            json!({
                "error": {
                    "message": err.to_string(),
                    "type": "server_error",
                    "code": "internal_server_error",
                }
            })
            .to_string()
            .into_bytes(),
        ));
    }
    let (stored, _) = router_core::config_store::load_from_bytes(Some(body.as_bytes()));
    if let Ok(mut guard) = state.stored.lock() {
        *guard = stored;
    }
    Ok(())
}

/// Run one pure write core against the fresh raw map,
/// persist when it changed, answer its status/body.
#[allow(clippy::needless_pass_by_value)] // outcome consumed by caller convention
fn run_write(state: &AppState, outcome: dashboard_writes::WriteOutcome) -> Response {
    if let Some(raw) = &outcome.raw
        && let Err(response) = persist_raw(state, raw)
    {
        return response;
    }
    reply_response(
        outcome.status,
        Some("application/json"),
        outcome.body.to_string().into_bytes(),
    )
}

fn fresh_raw(state: &AppState) -> serde_json::Map<String, Value> {
    raw_config_map(&fresh_stored(state))
}

async fn api_settings_write(
    State(state): State<std::sync::Arc<AppState>>,
    body: String,
) -> Response {
    let outcome = dashboard_writes::settings_write(&fresh_raw(&state), &body);
    if outcome.status != 200 {
        return run_write(&state, outcome);
    }
    // Go answers the full sanitized settings (GET shape).
    if let Some(raw) = &outcome.raw
        && let Err(response) = persist_raw(&state, raw)
    {
        return response;
    }
    let stored = fresh_stored(&state);
    Json(dashboard_api::settings_view(
        &raw_config_map(&stored),
        &stored.plugins,
    ))
    .into_response()
}

async fn api_combo_create(State(state): State<std::sync::Arc<AppState>>, body: String) -> Response {
    run_write(
        &state,
        dashboard_writes::combo_create(&fresh_raw(&state), &body),
    )
}

async fn api_combo_update(
    State(state): State<std::sync::Arc<AppState>>,
    Path(id): Path<String>,
    body: String,
) -> Response {
    run_write(
        &state,
        dashboard_writes::combo_update(&fresh_raw(&state), &id, &body),
    )
}

async fn api_combo_delete(
    State(state): State<std::sync::Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    run_write(
        &state,
        dashboard_writes::combo_delete(&fresh_raw(&state), &id),
    )
}

/// Catalog ids smart rules can claim: bare published ids.
fn candidate_ids(state: &AppState) -> Vec<String> {
    let mut ids: Vec<String> = catalog_snapshot(state)
        .iter()
        .map(|model| model.id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

async fn api_combo_preview(
    State(state): State<std::sync::Arc<AppState>>,
    Path(id): Path<String>,
    body: String,
) -> Response {
    run_write(
        &state,
        dashboard_writes::combo_smart(
            &fresh_raw(&state),
            &id,
            &body,
            &candidate_ids(&state),
            false,
        ),
    )
}

async fn api_combo_load(
    State(state): State<std::sync::Arc<AppState>>,
    Path(id): Path<String>,
    body: String,
) -> Response {
    run_write(
        &state,
        dashboard_writes::combo_smart(&fresh_raw(&state), &id, &body, &candidate_ids(&state), true),
    )
}

async fn api_combo_reconcile(
    State(state): State<std::sync::Arc<AppState>>,
    uri: axum::http::Uri,
) -> Response {
    let id = query_opt(uri.query(), "id");
    run_write(
        &state,
        dashboard_writes::combo_reconcile(
            &fresh_raw(&state),
            id.as_deref(),
            &candidate_ids(&state),
        ),
    )
}

/// Playground: validate + rebuild, then forward through the
/// same chat machinery (combo/failover/activity included);
/// the reply is the chat lane's verbatim, SSE when streamed.
async fn api_playground_chat(
    State(state): State<std::sync::Arc<AppState>>,
    caller_headers: HeaderMap,
    body: String,
) -> Response {
    let chat = match dashboard_writes::playground_body(&body) {
        Ok(chat) => chat,
        Err(outcome) => return run_write(&state, outcome),
    };
    let text = chat.to_string();
    let Some(parsed) = parse_request_body(&text) else {
        return error_response(400, "", "invalid request body", 0);
    };
    let started = std::time::Instant::now();
    match forward_chat(&state, &caller_headers, &parsed, "playground", started).await {
        Ok(reply) => {
            let request = parsed.clone();
            let (status, content_type, body) =
                tokio::task::spawn_blocking(move || transform_chat_reply(reply, &request))
                    .await
                    .unwrap_or_else(|_| {
                        (
                            502,
                            Some("application/json".to_string()),
                            br#"{"error":{"message":"translation failed","type":"api_error"}}"#
                                .to_vec(),
                        )
                    });
            reply_response(status, content_type.as_deref(), body)
        }
        Err(e) => error_response(e.status, &e.typ, &e.message, e.retry_after_ms),
    }
}

/// System restart: validate like Go, answer, then re-exec
/// this binary with its original arguments after a short
/// delay so the response flushes first. The listener fd is
/// close-on-exec, so the new image rebinds the same port.
async fn api_system_restart(headers: HeaderMap, body: String) -> Response {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    if let Some(outcome) = dashboard_writes::restart_validate(content_type, &body) {
        return reply_response(
            outcome.status,
            Some("application/json"),
            outcome.body.to_string().into_bytes(),
        );
    }
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        restart_process();
    });
    Json(json!({ "success": true, "restarting": true })).into_response()
}

#[cfg(unix)]
fn restart_process() {
    use std::os::unix::process::CommandExt as _;
    let Ok(exe) = std::env::current_exe() else {
        tracing::error!("restart: current_exe unavailable");
        return;
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let err = std::process::Command::new(exe).args(&args).exec(); // SPAWNS: system restart re-execs this binary, as the original restart handler does
    tracing::error!(%err, "restart: re-exec failed");
}

#[cfg(not(unix))]
fn restart_process() {
    tracing::error!("restart: re-exec unsupported on this platform");
}

async fn api_models_custom_write(
    State(state): State<std::sync::Arc<AppState>>,
    body: String,
) -> Response {
    run_write(
        &state,
        dashboard_writes::custom_model_write(&fresh_raw(&state), &body),
    )
}

async fn api_models_custom_delete(
    State(state): State<std::sync::Arc<AppState>>,
    Path(key): Path<String>,
) -> Response {
    run_write(
        &state,
        dashboard_writes::custom_model_delete(&fresh_raw(&state), &key),
    )
}

async fn api_provider_models_delete(
    State(state): State<std::sync::Arc<AppState>>,
    Path(provider): Path<String>,
) -> Response {
    run_write(
        &state,
        dashboard_writes::provider_models_delete(&fresh_raw(&state), &provider),
    )
}

async fn api_models_disabled_write(
    State(state): State<std::sync::Arc<AppState>>,
    Path(provider): Path<String>,
    body: String,
) -> Response {
    run_write(
        &state,
        dashboard_writes::disabled_write(&fresh_raw(&state), &provider, &body),
    )
}

async fn api_models_auto_disable(
    State(state): State<std::sync::Arc<AppState>>,
    body: String,
) -> Response {
    run_write(
        &state,
        dashboard_writes::auto_disable_write(&fresh_raw(&state), &body),
    )
}

async fn api_models_health_write(
    State(state): State<std::sync::Arc<AppState>>,
    body: String,
) -> Response {
    run_write(
        &state,
        dashboard_writes::health_write(&fresh_raw(&state), &body),
    )
}

async fn api_models_alias_write(
    State(state): State<std::sync::Arc<AppState>>,
    body: String,
) -> Response {
    run_write(
        &state,
        dashboard_writes::alias_write(&fresh_raw(&state), &body),
    )
}

async fn api_models_alias_delete(
    State(state): State<std::sync::Arc<AppState>>,
    uri: axum::http::Uri,
) -> Response {
    let alias = query_opt(uri.query(), "alias");
    run_write(
        &state,
        dashboard_writes::alias_delete(&fresh_raw(&state), alias.as_deref()),
    )
}

async fn api_cache_delete(uri: axum::http::Uri) -> Response {
    let model = query_opt(uri.query(), "model");
    let signature = query_opt(uri.query(), "signature");
    let stale = query_opt(uri.query(), "staleMs");
    let outcome =
        dashboard_writes::cache_delete(model.as_deref(), signature.as_deref(), stale.as_deref());
    reply_response(
        outcome.status,
        Some("application/json"),
        outcome.body.to_string().into_bytes(),
    )
}

async fn api_cache_entry_delete(uri: axum::http::Uri) -> Response {
    let id = query_opt(uri.query(), "id");
    let signature = query_opt(uri.query(), "signature");
    let outcome = dashboard_writes::cache_entry_delete(id.as_deref(), signature.as_deref());
    reply_response(
        outcome.status,
        Some("application/json"),
        outcome.body.to_string().into_bytes(),
    )
}

async fn api_breakers_reset_all(State(state): State<std::sync::Arc<AppState>>) -> Response {
    if let Ok(mut cooldowns) = state.cooldowns.lock() {
        cooldowns.clear_all();
    }
    Json(json!({ "status": "ok" })).into_response()
}

async fn api_breaker_reset(
    State(state): State<std::sync::Arc<AppState>>,
    Path((provider, model)): Path<(String, String)>,
) -> Response {
    let outcome = dashboard_writes::breaker_reset(&provider, &model);
    if outcome.status == 200
        && let Ok(mut cooldowns) = state.cooldowns.lock()
    {
        // Cooldowns key by bare model id; the provider segment
        // is validated, not keyed (single-lane ids are bare).
        cooldowns.clear(&model);
    }
    reply_response(
        outcome.status,
        Some("application/json"),
        outcome.body.to_string().into_bytes(),
    )
}

async fn api_console_level_write(
    State(state): State<std::sync::Arc<AppState>>,
    body: String,
) -> Response {
    let outcome = dashboard_writes::console_level_write(&body);
    if outcome.status == 200
        && let Some(level) = outcome.body.get("level").and_then(Value::as_str)
        && let Ok(mut guard) = state.console_level.lock()
    {
        *guard = Some(level.to_string());
    }
    reply_response(
        outcome.status,
        Some("application/json"),
        outcome.body.to_string().into_bytes(),
    )
}

async fn api_console_clear(State(state): State<std::sync::Arc<AppState>>) -> Response {
    // Truncate the daemon log (append-mode writers continue
    // at offset 0) and bump the epoch so streams emit clear.
    let path = console_log_path(&state);
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&path);
    if let Ok(mut epoch) = state.console_clear_epoch.lock() {
        *epoch += 1;
    }
    Json(json!({ "success": true })).into_response()
}

// ---------- dashboard usage/models /api reads ----------

/// Query value with presence (`None` when the key is absent,
/// unlike `dashboard::query_get` which answers `""`).
fn query_opt(query: Option<&str>, key: &str) -> Option<String> {
    let query = query?;
    query
        .split('&')
        .any(|pair| {
            !dashboard::query_get(Some(pair), key).is_empty()
                || pair == key
                || pair.starts_with(&format!("{key}="))
        })
        .then(|| dashboard::query_get(Some(query), key))
}

fn activity_snapshot(
    state: &AppState,
    now: i64,
) -> (Vec<activity::Event>, Vec<activity::InFlight>) {
    state.activity.lock().map_or_else(
        |_| (Vec::new(), Vec::new()),
        |mut store| (store.get_all_events(), store.get_in_flight(now)),
    )
}

async fn api_usage_stats(
    State(state): State<std::sync::Arc<AppState>>,
    uri: axum::http::Uri,
) -> Json<Value> {
    let now = now_ms();
    let (events, in_flight) = activity_snapshot(&state, now);
    let period = dashboard::query_get(uri.query(), "period");
    let views = query_opt(uri.query(), "views");
    Json(dashboard_usage::usage_stats_view(
        &events,
        &in_flight,
        &period,
        views.as_deref(),
        now,
        &activity::Tz::local(),
    ))
}

async fn api_usage_chart(
    State(state): State<std::sync::Arc<AppState>>,
    uri: axum::http::Uri,
) -> Json<Value> {
    let now = now_ms();
    let (events, _) = activity_snapshot(&state, now);
    let period = dashboard::query_get(uri.query(), "period");
    Json(dashboard_usage::usage_chart_view(
        &events,
        &period,
        now,
        &activity::Tz::local(),
    ))
}

async fn api_usage_dashboard(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let now = now_ms();
    let (events, _) = activity_snapshot(&state, now);
    Json(dashboard_usage::usage_dashboard_view(
        &events,
        now,
        &activity::Tz::local(),
    ))
}

async fn api_usage_api_keys(uri: axum::http::Uri) -> Json<Value> {
    let period = dashboard::query_get(uri.query(), "period");
    Json(dashboard_usage::usage_api_keys_view(
        &period,
        now_ms(),
        &activity::Tz::local(),
    ))
}

async fn api_request_details(
    State(state): State<std::sync::Arc<AppState>>,
    uri: axum::http::Uri,
) -> Json<Value> {
    let now = now_ms();
    let (events, _) = activity_snapshot(&state, now);
    let limit = query_opt(uri.query(), "limit");
    let offset = query_opt(uri.query(), "offset");
    let period = dashboard::query_get(uri.query(), "period");
    Json(dashboard_usage::request_details_view(
        &events,
        limit.as_deref(),
        offset.as_deref(),
        &period,
        now,
        &activity::Tz::local(),
    ))
}

async fn api_request_detail(
    State(state): State<std::sync::Arc<AppState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let (events, _) = activity_snapshot(&state, now_ms());
    let (status, view) = dashboard_usage::request_detail_view(&events, &id);
    reply_response(
        status,
        Some("application/json"),
        view.to_string().into_bytes(),
    )
}

async fn api_connection_usage(
    axum::extract::Path(connection_id): axum::extract::Path<String>,
) -> Response {
    let (status, view) = dashboard_usage::connection_usage_view(&connection_id);
    reply_response(
        status,
        Some("application/json"),
        view.to_string().into_bytes(),
    )
}

async fn api_cache(uri: axum::http::Uri) -> Json<Value> {
    let period = query_opt(uri.query(), "period");
    let since = query_opt(uri.query(), "since");
    let trend = query_opt(uri.query(), "trendHours");
    Json(dashboard_usage::cache_stats_view(
        period.as_deref(),
        since.as_deref(),
        trend.as_deref(),
        now_ms(),
        &activity::Tz::local(),
    ))
}

async fn api_cache_entries(uri: axum::http::Uri) -> Json<Value> {
    let page = query_opt(uri.query(), "page");
    let limit = query_opt(uri.query(), "limit");
    Json(dashboard_usage::cache_entries_view(
        page.as_deref(),
        limit.as_deref(),
    ))
}

async fn api_compression(uri: axum::http::Uri) -> Json<Value> {
    let period = query_opt(uri.query(), "period");
    let since = query_opt(uri.query(), "since");
    Json(dashboard_usage::compression_analytics_view(
        period.as_deref(),
        since.as_deref(),
        now_ms(),
        &activity::Tz::local(),
    ))
}

/// Minimal SSE body stream over an mpsc channel (no extra
/// stream combinator dependency beyond futures-core traits).
struct SseStream {
    rx: tokio::sync::mpsc::Receiver<Result<axum::body::Bytes, std::convert::Infallible>>,
}

impl futures_core::Stream for SseStream {
    type Item = Result<axum::body::Bytes, std::convert::Infallible>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

fn sse_response(
    rx: tokio::sync::mpsc::Receiver<Result<axum::body::Bytes, std::convert::Infallible>>,
) -> Response {
    let mut response = Response::new(Body::from_stream(SseStream { rx }));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache, no-transform"),
    );
    headers.insert(
        header::CONNECTION,
        header::HeaderValue::from_static("keep-alive"),
    );
    headers.insert("x-accel-buffering", header::HeaderValue::from_static("no"));
    response
}

async fn api_usage_stream(State(state): State<std::sync::Arc<AppState>>) -> Response {
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    tokio::spawn(async move {
        let mut last = String::new();
        let mut ticks: u64 = 0;
        loop {
            let now = now_ms();
            let (events, in_flight) = activity_snapshot(&state, now);
            let payload =
                dashboard_usage::usage_stream_payload(&events, &in_flight, now).to_string();
            let frame = if payload != last {
                last = payload.clone();
                Some(format!("data: {payload}\n\n"))
            } else if ticks.is_multiple_of(25) && ticks > 0 {
                Some(": ping\n\n".to_string())
            } else {
                None
            };
            if let Some(frame) = frame
                && tx.send(Ok(axum::body::Bytes::from(frame))).await.is_err()
            {
                return;
            }
            ticks += 1;
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
    sse_response(rx)
}

fn models_inputs(
    state: &AppState,
) -> (
    Vec<ModelDef>,
    Vec<router_core::config_store::Combo>,
    serde_json::Map<String, Value>,
) {
    let stored = fresh_stored(state);
    (
        catalog_snapshot(state),
        stored.combos.clone(),
        raw_config_map(&stored),
    )
}

async fn api_models_inventory(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let (catalog, combos, raw) = models_inputs(&state);
    Json(dashboard_models::inventory_view(&catalog, &combos, &raw))
}

async fn api_models_routable(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let (catalog, combos, raw) = models_inputs(&state);
    Json(dashboard_models::routable_view(&catalog, &combos, &raw))
}

async fn api_models_list(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let (catalog, combos, raw) = models_inputs(&state);
    Json(dashboard_models::models_list_view(&catalog, &combos, &raw))
}

async fn api_models_meta(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let (catalog, _, raw) = models_inputs(&state);
    Json(dashboard_models::meta_view(&catalog, &raw))
}

async fn api_models_disabled(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let (_, _, raw) = models_inputs(&state);
    Json(dashboard_models::disabled_view(&raw))
}

async fn api_models_alias(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let (_, _, raw) = models_inputs(&state);
    Json(dashboard_models::alias_view(&raw))
}

async fn api_models_custom(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let (_, _, raw) = models_inputs(&state);
    Json(dashboard_models::custom_view(&raw))
}

async fn api_models_deprecations(
    State(state): State<std::sync::Arc<AppState>>,
    uri: axum::http::Uri,
) -> Json<Value> {
    let (_, _, raw) = models_inputs(&state);
    let provider = dashboard::query_get(uri.query(), "provider");
    Json(dashboard_models::deprecations_view(&raw, &provider))
}

async fn api_models_health(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let (_, _, raw) = models_inputs(&state);
    Json(dashboard_models::health_view(&raw))
}

async fn api_models_caps(
    State(state): State<std::sync::Arc<AppState>>,
    uri: axum::http::Uri,
) -> Response {
    let (catalog, _, raw) = models_inputs(&state);
    let provider = dashboard::query_get(uri.query(), "provider");
    let (status, view) = dashboard_models::caps_view(&catalog, &raw, &provider);
    reply_response(
        status,
        Some("application/json"),
        view.to_string().into_bytes(),
    )
}

async fn api_models_route_check(
    State(state): State<std::sync::Arc<AppState>>,
    uri: axum::http::Uri,
) -> Response {
    let (catalog, combos, raw) = models_inputs(&state);
    let id = dashboard::query_get(uri.query(), "id");
    let (status, view) = dashboard_models::route_check_view(&catalog, &combos, &raw, &id);
    reply_response(
        status,
        Some("application/json"),
        view.to_string().into_bytes(),
    )
}

fn console_log_path(state: &AppState) -> std::path::PathBuf {
    state.data_dir.join("9router-rs.log")
}

async fn api_console_logs(
    State(state): State<std::sync::Arc<AppState>>,
    uri: axum::http::Uri,
) -> Json<Value> {
    let limit = dashboard::query_get(uri.query(), "limit")
        .parse::<usize>()
        .unwrap_or(0);
    Json(dashboard_models::console_logs_view(
        &console_log_path(&state),
        limit,
        now_ms(),
    ))
}

async fn api_console_level(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    // Dashboard-set level wins; else first RUST_LOG
    // directive's level (or the bare level), default info.
    if let Ok(level) = state.console_level.lock()
        && let Some(level) = level.as_deref()
    {
        return Json(dashboard_models::console_level_view(level));
    }
    let raw = std::env::var("RUST_LOG").unwrap_or_default();
    let level = raw
        .split(',')
        .next()
        .and_then(|directive| directive.rsplit('=').next())
        .unwrap_or("info");
    Json(dashboard_models::console_level_view(level))
}

async fn api_console_stream(State(state): State<std::sync::Arc<AppState>>) -> Response {
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    tokio::spawn(async move {
        let path = console_log_path(&state);
        let mut seen: Vec<String> = Vec::new();
        let mut ticks: u64 = 0;
        let mut epoch = state.console_clear_epoch.lock().map_or(0, |e| *e);
        loop {
            let current_epoch = state.console_clear_epoch.lock().map_or(0, |e| *e);
            if current_epoch != epoch {
                epoch = current_epoch;
                seen = Vec::new();
                if tx
                    .send(Ok(axum::body::Bytes::from(
                        dashboard_models::console_stream_clear_frame(),
                    )))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            let tail = dashboard_models::console_log_tail(&path, 200);
            let fresh: Vec<String> = if tail.len() >= seen.len() && tail[..seen.len()] == seen[..] {
                tail[seen.len()..].to_vec()
            } else {
                tail.clone()
            };
            if ticks == 0 {
                let entries = dashboard_models::console_entries_from_lines(
                    &tail,
                    &dashboard_api::format_rfc3339(now_ms()),
                );
                if let Some(frame) = dashboard_models::console_stream_init_frame(&entries)
                    && tx.send(Ok(axum::body::Bytes::from(frame))).await.is_err()
                {
                    return;
                }
            } else {
                for line in &fresh {
                    let entries = dashboard_models::console_entries_from_lines(
                        std::slice::from_ref(line),
                        &dashboard_api::format_rfc3339(now_ms()),
                    );
                    for entry in &entries {
                        let frame = dashboard_models::console_stream_line_frame(entry);
                        if tx.send(Ok(axum::body::Bytes::from(frame))).await.is_err() {
                            return;
                        }
                    }
                }
                if fresh.is_empty()
                    && ticks.is_multiple_of(25)
                    && tx
                        .send(Ok(axum::body::Bytes::from(": ping\n\n")))
                        .await
                        .is_err()
                {
                    return;
                }
            }
            seen = tail;
            ticks += 1;
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
    sse_response(rx)
}

async fn api_model_breakers(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let cooldowns = state
        .cooldowns
        .lock()
        .map_or_default(|guard| guard.snapshot());
    Json(dashboard_models::model_breakers_view(
        &cooldowns,
        &catalog_snapshot(&state),
        now_ms(),
    ))
}

async fn fetch_catalog(state: &AppState) -> Vec<ModelDef> {
    if let Ok(cached) = state.catalog.lock()
        && let Some(models) = cached.clone()
    {
        return models;
    }
    state.catalog_refreshing.store(true, Ordering::Relaxed);
    let fetched = fetch_catalog_live(state).await;
    let mut models = fetched.unwrap_or_else(zen_seed_models);
    if let Some(kilo) = fetch_kilo_catalog_live(state).await {
        models.extend(kilo);
    }
    if let Ok(mut cached) = state.catalog.lock() {
        *cached = Some(models.clone());
    }
    state.catalog_ready.store(true, Ordering::Relaxed);
    state.catalog_refreshing.store(false, Ordering::Relaxed);
    models
}

async fn fetch_catalog_live(state: &AppState) -> Option<Vec<ModelDef>> {
    // Hard outer bound: per-request timeouts do not cover every stage
    // (DNS/connect on some platforms), and a hung catalog fetch must
    // degrade to the seed catalog, never wedge the handler.
    tokio::time::timeout(
        std::time::Duration::from_secs(25),
        fetch_catalog_live_inner(state),
    )
    .await
    .ok()
    .flatten()
}

async fn fetch_catalog_live_inner(state: &AppState) -> Option<Vec<ModelDef>> {
    tracing::info!("catalog fetch: building client");
    let client = router_providers::fingerprint::bun_client().ok()?;
    let headers = {
        let mut store = state.store.lock().await;
        store.opencode_headers(None, true, now_ms()).ok()?
    };
    tracing::info!("catalog fetch: listing");
    let listing = client
        .get(format!("{ZEN_MODELS_URL}/models"))
        .timeout(std::time::Duration::from_secs(6))
        .headers(to_header_map(&headers))
        .send()
        .await
        .ok()?;
    let listing_status = i64::from(listing.status().as_u16());
    let listing_body = listing.text().await.ok()?;
    tracing::info!(status = listing_status, "catalog fetch: index");
    let index = client
        .get(MODELS_DEV_URL)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .ok()?;
    let index_status = i64::from(index.status().as_u16());
    let index_body = index.text().await.ok()?;
    tracing::info!(status = index_status, "catalog fetch: classify");
    // CPU-bound parse of a multi-MB index: keep it off the async
    // workers so the outer timeout can actually fire.
    tokio::task::spawn_blocking(move || {
        classify_catalog_fetch(listing_status, &listing_body, index_status, &index_body)
    })
    .await
    .ok()
    .flatten()
}

async fn fetch_kilo_catalog_live(state: &AppState) -> Option<Vec<ModelDef>> {
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        fetch_kilo_catalog_live_inner(state),
    )
    .await
    .ok()
    .flatten()
}

async fn fetch_kilo_catalog_live_inner(state: &AppState) -> Option<Vec<ModelDef>> {
    let client = wreq::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .ok()?;
    tracing::info!("kilo catalog fetch: listing");
    let listing = client
        .get(KILO_CATALOG_URL)
        .timeout(std::time::Duration::from_secs(15))
        .headers(to_header_map(&state.kilo_config.headers()))
        .send()
        .await
        .ok()?;
    let status = i64::from(listing.status().as_u16());
    let body = listing.text().await.ok()?;
    let extra = state.kilo_config.extra_ids.clone();
    tokio::task::spawn_blocking(move || kilo_classify_catalog(status, &body, &extra))
        .await
        .ok()
        .flatten()
}

fn to_header_map(headers: &BTreeMap<String, String>) -> wreq::header::HeaderMap {
    let mut map = wreq::header::HeaderMap::new();
    for (key, value) in headers {
        if let (Ok(name), Ok(value)) = (
            wreq::header::HeaderName::from_bytes(key.as_bytes()),
            wreq::header::HeaderValue::from_str(value),
        ) {
            map.insert(name, value);
        }
    }
    map
}

async fn models(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let models = fetch_catalog(&state).await;
    let mut data: Vec<Value> = models
        .iter()
        .map(|m| json!({ "id": m.id, "object": "model", "owned_by": m.source }))
        .collect();
    // Stored combos are listed as combo/<name> and execute with
    // member-order failover in the forward path.
    for combo in &stored_snapshot(&state).combos {
        data.push(json!({
            "id": router_core::config_store::combo_id(&combo.name),
            "object": "model",
            "owned_by": "combo",
        }));
    }
    Json(json!({ "object": "list", "data": data }))
}

fn error_response(status: i64, typ: &str, message: &str, retry_after_ms: i64) -> Response {
    let error = client_error(status, typ, message, retry_after_ms);
    let body = json!({
        "error": {
            "message": message,
            "type": error.typ,
            "code": error.code,
        }
    });
    let mut response = Response::new(Body::from(body.to_string()));
    *response.status_mut() = StatusCode::from_u16(u16::try_from(error.status).unwrap_or(500))
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        "application/json".parse().expect("static header"),
    );
    for (key, value) in retry_headers(&error) {
        if let (Ok(name), Ok(value)) = (
            header::HeaderName::from_bytes(key.as_bytes()),
            header::HeaderValue::from_str(&value),
        ) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

/// A buffered upstream reply, before wire translation.
struct UpstreamReply {
    status: u16,
    content_type: Option<String>,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
    model_id: String,
    /// Serving upstream id (`zen`/`kilo`), for activity.
    source: String,
    responses_wire: bool,
}

struct ForwardError {
    status: i64,
    message: String,
    typ: String,
    retry_after_ms: i64,
    /// Model/upstream the attempt died on, for activity;
    /// empty when resolution never got that far.
    model: String,
    source: String,
}

fn forward_error(status: i64, message: String) -> ForwardError {
    ForwardError {
        status,
        message,
        typ: String::new(),
        retry_after_ms: 0,
        model: String::new(),
        source: String::new(),
    }
}

fn forward_error_for(model: &ModelDef, status: i64, message: String) -> ForwardError {
    let mut error = forward_error(status, message);
    error.model.clone_from(&model.id);
    error.source.clone_from(&model.source);
    error
}

async fn chat_completions(
    State(state): State<std::sync::Arc<AppState>>,
    caller_headers: HeaderMap,
    body: String,
) -> Response {
    let started = std::time::Instant::now();
    let Some(parsed) = parse_request_body(&body) else {
        return error_response(400, "", "invalid request body", 0);
    };
    match forward_chat(&state, &caller_headers, &parsed, "chat", started).await {
        Ok(reply) => {
            // CPU-bound wire translation (responses decode, tool
            // filter) off the async workers.
            let request = parsed.clone();
            let (status, content_type, body) =
                tokio::task::spawn_blocking(move || transform_chat_reply(reply, &request))
                    .await
                    .unwrap_or_else(|_| {
                        (
                            502,
                            Some("application/json".to_string()),
                            br#"{"error":{"message":"translation failed","type":"api_error"}}"#
                                .to_vec(),
                        )
                    });
            reply_response(status, content_type.as_deref(), body)
        }
        Err(e) => error_response(e.status, &e.typ, &e.message, e.retry_after_ms),
    }
}

fn reply_response(status: u16, content_type: Option<&str>, body: Vec<u8>) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    if let Some(content_type) = content_type
        && let Ok(value) = header::HeaderValue::from_str(content_type)
    {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    response
}

/// Resolve the model/combo and forward one chat-shaped body with
/// same-model retry (429/5xx, Retry-After/backoff within the
/// stored retry budget) and failover (combo order, else
/// closest-shape pick), per bansos `forward`. Decision cores are
/// recorded in `porting/README.md`.
/// Forward + activity recording: in-flight registration while
/// the attempt driver runs, then one completed/error event
/// (`recordCompletion`/`recordError` in the original).
async fn forward_chat(
    state: &std::sync::Arc<AppState>,
    caller_headers: &HeaderMap,
    parsed: &router_translator::value::Value,
    kind: &str,
    started: std::time::Instant,
) -> Result<UpstreamReply, ForwardError> {
    let requested = parsed
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("big-pickle")
        .to_string();
    let client = dashboard::detect_harness(
        caller_headers
            .get("x-bansos-client")
            .and_then(|v| v.to_str().ok()),
        caller_headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok()),
    );
    let source_of = |model: &str| {
        failover::resolve_model(&catalog_snapshot(state), model)
            .map_or_else(|| "unknown".to_string(), |found| found.source.clone())
    };
    let flight = state.activity.lock().map_or(0, |mut store| {
        store.start_request(activity::InFlight {
            id: 0,
            timestamp: now_ms(),
            client: client.clone(),
            model: requested.clone(),
            requested_model: requested.clone(),
            upstream: source_of(&requested),
        })
    });
    let result = forward_chat_inner(state, caller_headers, parsed).await;
    let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    if let Ok(mut store) = state.activity.lock() {
        store.end_request(flight);
        match &result {
            Ok(reply) => {
                let usage = usage_from_reply(reply);
                store.record(
                    activity::Input {
                        kind: kind.to_string(),
                        model: reply.model_id.clone(),
                        requested_model: requested.clone(),
                        upstream: reply.source.clone(),
                        input_tokens: usage.map_or(0, |u| u.input),
                        output_tokens: usage.map_or(0, |u| u.output),
                        // recordCompletion always sets cachedTokens
                        // (0 when the upstream reported none).
                        cached_tokens: Some(usage.map_or(0, |u| u.cached)),
                        duration_ms,
                        status: "ok".to_string(),
                        status_code: None,
                        finish_reason: finish_reason_from_reply(reply),
                        tool_calls: None,
                        failover_from: if reply.model_id == requested {
                            String::new()
                        } else {
                            requested.clone()
                        },
                        client,
                    },
                    now_ms(),
                );
            }
            Err(error) => {
                let model = if error.model.is_empty() {
                    requested.clone()
                } else {
                    error.model.clone()
                };
                let upstream = if error.source.is_empty() {
                    source_of(&requested)
                } else {
                    error.source.clone()
                };
                store.record(
                    activity::Input {
                        kind: kind.to_string(),
                        model,
                        requested_model: requested.clone(),
                        upstream,
                        duration_ms,
                        status: "error".to_string(),
                        status_code: Some(error.status),
                        client,
                        ..activity::Input::default()
                    },
                    now_ms(),
                );
            }
        }
    }
    result
}

/// Usage from a buffered reply: JSON body directly, SSE by
/// scanning frames for the last usage-bearing chunk.
fn usage_from_reply(reply: &UpstreamReply) -> Option<dashboard::TokenUsage> {
    if let Ok(value) = serde_json::from_slice::<Value>(&reply.body)
        && let Some(usage) = dashboard::extract_usage(&value)
    {
        return Some(usage);
    }
    let text = String::from_utf8_lossy(&reply.body);
    let mut found = None;
    for line in text.lines() {
        if let Some(data) = line.strip_prefix("data:")
            && let Ok(value) = serde_json::from_str::<Value>(data.trim())
            && let Some(usage) = dashboard::extract_usage(&value)
        {
            found = Some(usage);
        }
    }
    found
}

fn finish_reason_from_reply(reply: &UpstreamReply) -> String {
    let from_value = |value: &Value| {
        value
            .get("choices")
            .and_then(|choices| choices.get(0))
            .and_then(|choice| choice.get("finish_reason"))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    if let Ok(value) = serde_json::from_slice::<Value>(&reply.body)
        && let Some(reason) = from_value(&value)
    {
        return reason;
    }
    let text = String::from_utf8_lossy(&reply.body);
    let mut found = String::new();
    for line in text.lines() {
        if let Some(data) = line.strip_prefix("data:")
            && let Ok(value) = serde_json::from_str::<Value>(data.trim())
            && let Some(reason) = from_value(&value)
        {
            found = reason;
        }
    }
    found
}

#[allow(clippy::too_many_lines)] // attempt driver mirrors bansos forward
async fn forward_chat_inner(
    state: &std::sync::Arc<AppState>,
    caller_headers: &HeaderMap,
    parsed: &router_translator::value::Value,
) -> Result<UpstreamReply, ForwardError> {
    let requested = parsed
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("big-pickle")
        .to_string();
    let catalog = fetch_catalog(state).await;
    let combo = failover::find_combo(&stored_snapshot(state).combos, &requested, |id| {
        failover::resolve_model(&catalog, id).is_some()
    })
    .cloned();
    let mut queue: Vec<ModelDef> = Vec::new();
    if let Some(combo) = &combo {
        queue = failover::combo_queue(combo, &catalog)
            .map_err(|message| forward_error(400, message))?;
    }
    let model = if let Some(first) = queue.first() {
        first.clone()
    } else if let Some(found) = failover::resolve_model(&catalog, &requested) {
        found.clone()
    } else {
        return Err(forward_error(400, format!("unknown model: {requested}")));
    };

    let security_owned = stored_snapshot(state).security;
    let security = &security_owned;
    let allowed = failover::failover_allowed(
        caller_headers
            .get("x-bansos-no-failover")
            .and_then(|v| v.to_str().ok()),
        security,
    );
    let mut tried: BTreeSet<String> = BTreeSet::from([model.id.clone()]);
    let (needs_tools, needs_vision, _, _) = failover::capability(parsed, &model);
    for candidate in &catalog {
        if failover::capability(parsed, candidate).2 {
            tried.insert(candidate.id.clone());
        }
    }
    let mut current = model.clone();
    let mut transient: Option<ForwardError> = None;
    let cooling = |state: &AppState| {
        state
            .cooldowns
            .lock()
            .map_or_else(|_| BTreeSet::new(), |mut c| c.cooling_ids(now_ms()))
    };
    let advance = |next: ModelDef, current: &mut ModelDef, tried: &mut BTreeSet<String>| {
        tried.insert(next.id.clone());
        *current = next;
    };
    if allowed && failover::capability(parsed, &current).2 {
        let what = failover::capability(parsed, &current).3;
        transient = Some(forward_error_for(
            &current,
            400,
            format!("model {} does not support {what}", current.id),
        ));
        if let Some(next) = failover::select_failover(
            &current,
            &catalog,
            &tried,
            security,
            true,
            &queue,
            &cooling(state),
        ) {
            advance(next, &mut current, &mut tried);
        }
    }
    if allowed && current.id == model.id {
        let remaining = state.cooldowns.lock().map_or(0, |mut c| {
            if c.is_cooling_down(&current.id, now_ms()) {
                c.remaining_ms(&current.id, now_ms())
            } else {
                0
            }
        });
        if remaining > 0 {
            let mut error = forward_error_for(
                &current,
                429,
                "model is cooling down after a recent rate limit; retry shortly or pick another model"
                    .to_string(),
            );
            error.retry_after_ms = remaining;
            transient = Some(error);
            if let Some(next) = failover::select_failover(
                &current,
                &catalog,
                &tried,
                security,
                true,
                &queue,
                &cooling(state),
            ) {
                advance(next, &mut current, &mut tried);
            }
        }
    }

    let attempts = failover::max_attempts(queue.len());
    for attempt in 0..=attempts {
        if current.id != model.id || attempt > 0 {
            tracing::warn!(
                from = %model.id,
                to = %current.id,
                attempt,
                status = transient.as_ref().map_or(0, |e| e.status),
                "upstream rejected - fallback used"
            );
        }
        if !failover::upstream_allowed(security, &current.source) {
            let message = if security.allowed_upstreams.is_empty() {
                "strict security mode blocks external LLM requests until security.allowedUpstreams explicitly permits a provider"
                    .to_string()
            } else {
                format!(
                    "upstream {:?} is not allowed by strict security policy",
                    current.source
                )
            };
            let mut error = forward_error_for(&current, 403, message);
            error.typ = "security_policy_error".to_string();
            return Err(error);
        }

        let mut reply = match send_once(state, caller_headers, &current, parsed.clone()).await {
            Ok(reply) => reply,
            Err(error) => {
                transient = Some(forward_error_for(&current, 502, error.message));
                match failover::select_failover(
                    &current,
                    &catalog,
                    &tried,
                    security,
                    allowed,
                    &queue,
                    &cooling(state),
                ) {
                    Some(next) => {
                        advance(next, &mut current, &mut tried);
                        continue;
                    }
                    None => break,
                }
            }
        };

        // Same-model retry on 429/5xx within the total wait budget.
        let mut waited_ms: i64 = 0;
        for retry in 0..stored_snapshot(state).retry.max_retries {
            let decision = failover::retry_decision(
                allowed,
                i64::from(reply.status),
                reply.headers.get("x-should-retry").map(String::as_str),
                reply.headers.get("retry-after").map_or("", String::as_str),
                reply
                    .headers
                    .get("retry-after-ms")
                    .map_or("", String::as_str),
                retry,
                waited_ms,
                stored_snapshot(state).retry.max_timeout_seconds,
            );
            let Some((retry_ms, wait_ms)) = decision else {
                break;
            };
            tracing::warn!(
                model = %current.id,
                status = reply.status,
                retry = retry + 1,
                retry_ms,
                "upstream transient failure, retrying same model after backoff"
            );
            tokio::time::sleep(std::time::Duration::from_millis(
                u64::try_from(wait_ms).unwrap_or(0),
            ))
            .await;
            waited_ms += retry_ms;
            if let Ok(next_reply) = send_once(state, caller_headers, &current, parsed.clone()).await
            {
                reply = next_reply;
            } else {
                reply = UpstreamReply {
                    status: 502,
                    content_type: None,
                    headers: BTreeMap::new(),
                    body: Vec::new(),
                    model_id: current.id.clone(),
                    source: current.source.clone(),
                    responses_wire: false,
                };
                break;
            }
        }

        if reply.status >= 400 {
            let (mut err_msg, err_code) = upstream_error_parts(&reply.body, security.strict());
            if err_msg.is_empty() {
                err_msg = format!("upstream returned HTTP {}", reply.status);
            }
            if err_code == "PAID_MODEL_AUTH_REQUIRED" {
                let mut error = forward_error_for(
                    &current,
                    401,
                    format!(
                        "{} is a paid {} model and needs a signed-in account with credits or a BYOK route (set KILO_API_KEY, or kiloApiKey + kiloModels in ~/.bansos/config.json, then restart). Anonymous access only covers free models, rate-limited per IP.",
                        current.id, current.source
                    ),
                );
                error.typ = "authentication_error".to_string();
                return Err(error);
            }
            let Some(classified) = failover::transient_classify(
                i64::from(reply.status),
                &err_code,
                &err_msg,
                needs_tools,
                needs_vision,
                reply.headers.get("retry-after").map_or("", String::as_str),
                reply
                    .headers
                    .get("retry-after-ms")
                    .map_or("", String::as_str),
            ) else {
                return Err(forward_error_for(
                    &current,
                    i64::from(reply.status),
                    err_msg,
                ));
            };
            let wait_ms = state
                .cooldowns
                .lock()
                .map_or(classified.wait_ms.max(0), |mut c| {
                    c.apply_mark(&current.id, classified, now_ms())
                });
            let mut error = forward_error_for(&current, i64::from(reply.status), err_msg);
            error.retry_after_ms = wait_ms;
            transient = Some(error);
            match failover::select_failover(
                &current,
                &catalog,
                &tried,
                security,
                allowed,
                &queue,
                &cooling(state),
            ) {
                Some(next) => {
                    advance(next, &mut current, &mut tried);
                    continue;
                }
                None => break,
            }
        }

        if let Some(message) = failover::envelope_error(&reply.body, reply.content_type.as_deref())
        {
            transient = Some(forward_error_for(&current, 502, message));
            match failover::select_failover(
                &current,
                &catalog,
                &tried,
                security,
                allowed,
                &queue,
                &cooling(state),
            ) {
                Some(next) => {
                    advance(next, &mut current, &mut tried);
                    continue;
                }
                None => break,
            }
        }
        let peeked = failover::peek_stream_error(&reply.body, reply.content_type.as_deref());
        if !peeked.is_empty() {
            transient = Some(forward_error_for(&current, 502, peeked));
            match failover::select_failover(
                &current,
                &catalog,
                &tried,
                security,
                allowed,
                &queue,
                &cooling(state),
            ) {
                Some(next) => {
                    advance(next, &mut current, &mut tried);
                    continue;
                }
                None => break,
            }
        }
        return Ok(reply);
    }
    match transient {
        Some(error) => Err(error),
        None => Err(forward_error(
            502,
            "no upstream candidates left".to_string(),
        )),
    }
}

/// Error message/code extraction from an upstream error body
/// (strict security suppresses the upstream message text).
fn upstream_error_parts(body: &[u8], strict: bool) -> (String, String) {
    // Status is filled by the caller; the default message needs it,
    // so this returns the extracted parts only.
    let mut err_msg = String::new();
    let mut err_code = String::new();
    if let Ok(parsed) = router_translator::value::Value::parse(&String::from_utf8_lossy(body)) {
        if let Some(code) = parsed
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(|c| c.as_str())
        {
            err_code = code.to_string();
        }
        if err_code.is_empty()
            && let Some(code) = parsed.get("error_type").and_then(|c| c.as_str())
        {
            err_code = code.to_string();
        }
        if !strict {
            if let Some(message) = parsed
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
            {
                err_msg = message.to_string();
            } else if let Some(message) = parsed.get("message").and_then(|m| m.as_str()) {
                err_msg = message.to_string();
            } else if !body.is_empty() {
                err_msg = String::from_utf8_lossy(&body[..body.len().min(256)]).into_owned();
            }
        }
    } else if !strict && !body.is_empty() {
        err_msg = String::from_utf8_lossy(&body[..body.len().min(256)]).into_owned();
    }
    (err_msg, err_code)
}

/// One attempt against one model's lane (Zen executor with its
/// fingerprint rotation, or paced Kilo).
async fn send_once(
    state: &std::sync::Arc<AppState>,
    caller_headers: &HeaderMap,
    model: &ModelDef,
    parsed: router_translator::value::Value,
) -> Result<UpstreamReply, ForwardError> {
    if model.source == "kilo" {
        return kilo_chat(state, model, parsed.clone()).await;
    }

    let caller: BTreeMap<String, Vec<String>> = caller_headers
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|v| (k.as_str().to_string(), vec![v.to_string()]))
        })
        .collect();
    let headers = {
        let mut store = state.store.lock().await;
        match store.opencode_headers(Some(&caller), false, now_ms()) {
            Ok(headers) => headers,
            Err(e) => return Err(forward_error(500, e)),
        }
    };
    let mut headers: BTreeMap<String, String> = headers
        .into_iter()
        .map(|(k, v)| (k.to_lowercase(), v))
        .collect();
    headers.insert("content-type".to_string(), "application/json".to_string());
    headers.insert("accept".to_string(), "*/*".to_string());
    headers.insert("accept-encoding".to_string(), "gzip, deflate".to_string());
    let session = headers
        .get("x-opencode-session")
        .cloned()
        .unwrap_or_default();
    let free_auth = headers.get("authorization").map(String::as_str) == Some("Bearer public");
    let rotation_disabled =
        zen_rotation_disabled(&std::env::var("ROUTER_ZEN_ROTATION").unwrap_or_default());

    let plan = attempt_plan(
        &parsed,
        &model.id,
        &model.wire_api,
        model.max_tokens,
        model.reasoning,
        &session,
    );
    let url = if plan.responses_wire {
        format!("{ZEN_INFERENCE_URL}/responses")
    } else {
        format!("{ZEN_INFERENCE_URL}/chat/completions")
    };
    let client = match router_providers::fingerprint::bun_client() {
        Ok(client) => client,
        Err(e) => {
            return Err(forward_error(502, format!("upstream request failed: {e}")));
        }
    };
    let send = |url: String, headers: BTreeMap<String, String>, payload: Vec<u8>| {
        let client = client.clone();
        async move {
            let response = client
                .post(&url)
                .timeout(std::time::Duration::from_secs(120))
                .headers(to_header_map(&headers))
                .body(payload)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = response.status().as_u16();
            let resp_headers: BTreeMap<String, String> = response
                .headers()
                .iter()
                .filter_map(|(k, v)| {
                    v.to_str()
                        .ok()
                        .map(|v| (k.as_str().to_lowercase(), v.to_string()))
                })
                .collect();
            let body = response.bytes().await.map_err(|e| e.to_string())?;
            Ok((status, resp_headers, body.to_vec()))
        }
    };
    let outcome = {
        let mut store = state.store.lock().await;
        execute_zen(
            &mut store,
            &url,
            &plan,
            &model.wire_api,
            headers,
            free_auth,
            rotation_disabled,
            now_ms(),
            send,
        )
        .await
    };
    match outcome {
        Ok(outcome) => {
            tracing::info!(
                model = %model.id,
                status = outcome.status,
                rotations = outcome.rotations,
                "zen attempt finished"
            );
            Ok(UpstreamReply {
                status: outcome.status,
                content_type: outcome.headers.get("content-type").cloned(),
                headers: outcome.headers.clone(),
                body: outcome.body,
                model_id: model.id.clone(),
                source: model.source.clone(),
                responses_wire: plan.responses_wire,
            })
        }
        Err(e) => Err(forward_error(502, format!("upstream request failed: {e}"))),
    }
}

async fn kilo_chat(
    state: &std::sync::Arc<AppState>,
    model: &ModelDef,
    parsed: router_translator::value::Value,
) -> Result<UpstreamReply, ForwardError> {
    {
        let mut pacer = state.kilo_pacer.lock().await;
        let wait = pacer.wait_ms(model, now_ms());
        if wait > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(
                u64::try_from(wait).unwrap_or(0),
            ))
            .await;
        }
        pacer.mark_start(model, now_ms());
    }
    let mut body = parsed.with(
        "model",
        router_translator::value::Value::from(model.id.as_str()),
    );
    clamp_max_tokens(&mut body, model.max_tokens, model.reasoning);
    let payload = router_translator::ordered::ordered_marshal(&body);
    let mut headers = state.kilo_config.headers();
    headers.insert("content-type".to_string(), "application/json".to_string());
    headers.insert("accept".to_string(), "*/*".to_string());
    let client = match wreq::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(client) => client,
        Err(e) => {
            return Err(forward_error(502, format!("upstream request failed: {e}")));
        }
    };
    let sent = client
        .post(KILO_CHAT_URL)
        .timeout(std::time::Duration::from_secs(120))
        .headers(to_header_map(&headers))
        .body(payload)
        .send()
        .await;
    match sent {
        Ok(upstream) => {
            let status = upstream.status().as_u16();
            let content_type = upstream
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let resp_headers: BTreeMap<String, String> = upstream
                .headers()
                .iter()
                .filter_map(|(k, v)| {
                    v.to_str()
                        .ok()
                        .map(|v| (k.as_str().to_lowercase(), v.to_string()))
                })
                .collect();
            match upstream.bytes().await {
                Ok(bytes) => {
                    tracing::info!(model = %model.id, status, "kilo attempt finished");
                    Ok(UpstreamReply {
                        status,
                        content_type,
                        headers: resp_headers,
                        body: bytes.to_vec(),
                        model_id: model.id.clone(),
                        source: model.source.clone(),
                        responses_wire: false,
                    })
                }
                Err(e) => Err(forward_error(502, format!("upstream request failed: {e}"))),
            }
        }
        Err(e) => Err(forward_error(502, format!("upstream request failed: {e}"))),
    }
}

// ---------- wire translation (translator sub-unit B) ----------

use router_translator::anthropic::{
    openai_completion_to_anthropic_message, parse_anthropic_request,
};
use router_translator::caller_tools::CallerTools;
use router_translator::responses::render_response;
use router_translator::responses::to_chat_response;
use router_translator::responses_endpoint::{
    err_body, responses_turn_to_chat_body, sse_error_message,
};
use router_translator::stream::{
    AnthropicEncoder, ChatStreamDecoder, ChatToolCallFilter, ResponsesEncoder, SseFrameSplitter,
    frame_data,
};
use router_translator::value::Value as TtValue;

fn split_frames(body: &[u8]) -> Vec<String> {
    let mut splitter = SseFrameSplitter::new();
    let mut frames = splitter.push_bytes(body);
    if let Some(rest) = splitter.finish() {
        frames.push(rest);
    }
    frames
}

fn is_event_stream(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|ct| ct.contains("text/event-stream"))
}

/// Decode a responses-wire reply back to chat shape: JSON via
/// `to_chat_response`, SSE via the chat stream decoder. `None`
/// when the body does not parse (caller passes it through).
fn decode_responses_reply(
    reply: &UpstreamReply,
    stream_requested: bool,
) -> Option<(String, Vec<u8>)> {
    let content_type = reply.content_type.as_deref().unwrap_or("");
    if !stream_requested || content_type.contains("json") {
        let parsed = TtValue::parse_bytes(&reply.body).ok()?;
        let chat = to_chat_response(&parsed, &reply.model_id);
        return Some((
            "application/json".to_string(),
            chat.to_json_string().into_bytes(),
        ));
    }
    let mut decoder = ChatStreamDecoder::new(&reply.model_id);
    let mut out = String::new();
    {
        use std::fmt::Write as _;
        for frame in split_frames(&reply.body) {
            for chunk in decoder.push(&frame) {
                let _ = write!(out, "data: {}\n\n", chunk.to_json_string());
            }
        }
        for chunk in decoder.finish() {
            let _ = write!(out, "data: {}\n\n", chunk.to_json_string());
        }
    }
    out.push_str("data: [DONE]\n\n");
    Some(("text/event-stream".to_string(), out.into_bytes()))
}

/// Run a chat SSE body through the injected-tool-call filter,
/// guaranteeing a terminating `[DONE]`.
fn filter_chat_sse(body: &[u8], request: &TtValue) -> Vec<u8> {
    let tools = CallerTools::from_body(request);
    let mut filter = ChatToolCallFilter::new(tools);
    let mut out = String::new();
    let mut saw_done = false;
    for frame in split_frames(body) {
        if frame_data(&frame).as_deref() == Some("[DONE]") {
            saw_done = true;
        }
        let rewritten = filter.rewrite_frame(&frame);
        out.push_str(&rewritten);
        if !rewritten.ends_with("\n\n") {
            out.push('\n');
        }
    }
    let tail = filter.flush();
    if !tail.is_empty() {
        out.push_str(&tail);
    }
    if !saw_done {
        out.push_str("\ndata: [DONE]\n\n");
    }
    out.into_bytes()
}

/// Fold a forced-stream chat SSE body into one chat completion
/// (the original's `streamToChatResponse`): content/reasoning
/// concatenated, tool calls accumulated by index and bridged onto
/// caller tools (unbridgeable injected calls dropped), usage and
/// finish reason from the last chunk that carried them.
#[derive(Default)]
struct FoldCall {
    id: String,
    name: String,
    args: String,
}

#[allow(clippy::too_many_lines)] // one fold pass, mirroring streamToChatResponse
fn fold_chat_sse(
    body: &[u8],
    model_id: &str,
    tools: Option<&CallerTools>,
) -> Result<TtValue, String> {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut finish = "stop".to_string();
    let mut usage: Option<TtValue> = None;
    let mut stream_err = String::new();
    let mut calls: std::collections::BTreeMap<i64, FoldCall> = std::collections::BTreeMap::new();
    for frame in split_frames(body) {
        let Some(data) = frame_data(&frame) else {
            continue;
        };
        if data == "[DONE]" {
            break;
        }
        let Ok(chunk) = TtValue::parse(&data) else {
            continue;
        };
        if stream_err.is_empty()
            && let Some(message) = chunk
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
        {
            stream_err = message.to_string();
        }
        if let Some(u) = chunk.get("usage")
            && *u != TtValue::Null
        {
            usage = Some(u.clone());
        }
        let Some(choice) = chunk.get("choices").and_then(|c| match c {
            TtValue::Array(items) => items.first().cloned(),
            _ => None,
        }) else {
            continue;
        };
        if let Some(fr) = choice.get("finish_reason").and_then(|f| f.as_str())
            && !fr.is_empty()
        {
            finish = fr.to_string();
        }
        let Some(delta) = choice.get("delta").cloned() else {
            continue;
        };
        if let Some(c) = delta.get("content").and_then(|c| c.as_str()) {
            content.push_str(c);
        }
        if let Some(r) = delta.get("reasoning").and_then(|r| r.as_str())
            && !r.is_empty()
        {
            reasoning.push_str(r);
        } else if let Some(r) = delta.get("reasoning_content").and_then(|r| r.as_str()) {
            reasoning.push_str(r);
        }
        if let Some(TtValue::Array(tcs)) = delta.get("tool_calls") {
            for tc in tcs {
                let index = tc.get("index").and_then(TtValue::as_f64).map_or(0, |n| {
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        n as i64
                    }
                });
                let slot = calls.entry(index).or_default();
                if let Some(id) = tc.get("id").and_then(|i| i.as_str()) {
                    slot.id = id.to_string();
                }
                if let Some(function) = tc.get("function") {
                    if let Some(name) = function.get("name").and_then(|n| n.as_str()) {
                        slot.name = name.to_string();
                    }
                    if let Some(args) = function.get("arguments").and_then(|a| a.as_str()) {
                        slot.args.push_str(args);
                    }
                }
            }
        }
    }
    let mut tool_calls: Vec<TtValue> = Vec::new();
    for call in calls.values() {
        if call.name.is_empty() {
            continue;
        }
        let id = if call.id.is_empty() {
            format!("call_{}", now_ms() % 1_000_000_000)
        } else {
            call.id.clone()
        };
        let args = if call.args.is_empty() {
            "{}".to_string()
        } else {
            call.args.clone()
        };
        let translated = match tools {
            Some(tools) if tools.has(&call.name) => {
                Some(tools.own_args(&call.name, &args).unwrap_or(
                    router_translator::caller_tools::TranslatedCall {
                        name: call.name.clone(),
                        arguments: args,
                    },
                ))
            }
            Some(tools) => tools.bridge(&call.name, &args, &id),
            None => None,
        };
        let Some(translated) = translated else {
            continue;
        };
        tool_calls.push(TtValue::Object(vec![
            ("id".to_string(), TtValue::from(id.as_str())),
            ("type".to_string(), TtValue::from("function")),
            (
                "function".to_string(),
                TtValue::Object(vec![
                    ("name".to_string(), TtValue::from(translated.name.as_str())),
                    (
                        "arguments".to_string(),
                        TtValue::from(translated.arguments.as_str()),
                    ),
                ]),
            ),
        ]));
    }
    if tool_calls.is_empty() && finish == "tool_calls" {
        finish = "stop".to_string();
    }
    if !stream_err.is_empty() && content.is_empty() && reasoning.is_empty() && tool_calls.is_empty()
    {
        return Err(stream_err);
    }
    let mut message = vec![
        ("role".to_string(), TtValue::from("assistant")),
        ("content".to_string(), TtValue::from(content.as_str())),
    ];
    if !reasoning.is_empty() {
        // reasoning_content when some calls were filtered out.
        let key = if tool_calls.len() < calls.len() {
            "reasoning_content"
        } else {
            "reasoning"
        };
        message.push((key.to_string(), TtValue::from(reasoning.as_str())));
    }
    if !tool_calls.is_empty() {
        message.push(("tool_calls".to_string(), TtValue::Array(tool_calls)));
    }
    let mut out = vec![
        (
            "id".to_string(),
            TtValue::from(format!("chatcmpl-{}", now_ms() % 1_000_000_000_000).as_str()),
        ),
        ("object".to_string(), TtValue::from("chat.completion")),
        ("created".to_string(), TtValue::from(now_ms() / 1000)),
        ("model".to_string(), TtValue::from(model_id)),
        (
            "choices".to_string(),
            TtValue::Array(vec![TtValue::Object(vec![
                ("index".to_string(), TtValue::from(0_i64)),
                ("message".to_string(), TtValue::Object(message)),
                ("finish_reason".to_string(), TtValue::from(finish.as_str())),
            ])]),
        ),
    ];
    if let Some(usage) = usage {
        out.push(("usage".to_string(), usage));
    }
    Ok(TtValue::Object(out))
}

fn looks_like_sse(body: &[u8], content_type: Option<&str>) -> bool {
    if is_event_stream(content_type) {
        return true;
    }
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim_start();
    trimmed.starts_with("data:") || trimmed.starts_with("event:")
}

/// Translate a buffered upstream reply for `/v1/chat/completions`:
/// responses-wire decode first, then the tool-call filter on
/// streamed replies. Error replies pass through untouched.
fn transform_chat_reply(reply: UpstreamReply, request: &TtValue) -> (u16, Option<String>, Vec<u8>) {
    if !(200..300).contains(&reply.status) {
        return (reply.status, reply.content_type, reply.body);
    }
    let stream_requested = request
        .get("stream")
        .and_then(TtValue::as_bool)
        .unwrap_or(false);
    let (content_type, body) = if reply.responses_wire {
        match decode_responses_reply(&reply, stream_requested) {
            Some(decoded) => (Some(decoded.0), decoded.1),
            None => (reply.content_type.clone(), reply.body.clone()),
        }
    } else {
        (reply.content_type.clone(), reply.body.clone())
    };
    if stream_requested && is_event_stream(content_type.as_deref()) {
        let filtered = filter_chat_sse(&body, request);
        return (reply.status, content_type, filtered);
    }
    if !stream_requested && looks_like_sse(&body, content_type.as_deref()) {
        // The Zen transform forces upstream streaming; fold the
        // chunks back into one completion for a non-stream caller.
        let tools = CallerTools::from_body(request);
        return match fold_chat_sse(&body, &reply.model_id, tools.as_ref()) {
            Ok(completion) => (
                reply.status,
                Some("application/json".to_string()),
                completion.to_json_string().into_bytes(),
            ),
            Err(message) => (
                502,
                Some("application/json".to_string()),
                json!({"error": {"message": message, "type": "upstream_error"}})
                    .to_string()
                    .into_bytes(),
            ),
        };
    }
    (reply.status, content_type, body)
}

fn anthropic_error_type(status: u16) -> &'static str {
    match status {
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        413 => "request_too_large",
        429 => "rate_limit_error",
        503 | 529 => "overloaded_error",
        500.. => "api_error",
        _ => "invalid_request_error",
    }
}

fn anthropic_error_response(status: u16, message: &str) -> Response {
    let body = json!({
        "type": "error",
        "error": { "type": anthropic_error_type(status), "message": message },
    });
    reply_response(
        status,
        Some("application/json"),
        body.to_string().into_bytes(),
    )
}

/// Raise a buffered chat reply to Anthropic shape: message JSON for
/// non-streaming, encoder SSE for streaming. A responses-wire reply
/// is decoded to chat first. `Err((status, message))` for an
/// upstream error reply or an unparseable body.
fn transform_anthropic_reply(
    reply: &UpstreamReply,
    chat_body: &TtValue,
    stream: bool,
) -> Result<(String, Vec<u8>), (u16, String)> {
    if !(200..300).contains(&reply.status) {
        let message = TtValue::parse_bytes(&reply.body)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "upstream error".to_string());
        return Err((reply.status, message));
    }
    // Normalize to a chat-shaped body first.
    let (content_type, body) = if reply.responses_wire {
        match decode_responses_reply(reply, stream) {
            Some(decoded) => decoded,
            None => (
                reply.content_type.clone().unwrap_or_default(),
                reply.body.clone(),
            ),
        }
    } else {
        (
            reply.content_type.clone().unwrap_or_default(),
            reply.body.clone(),
        )
    };
    if !stream {
        let parsed = if looks_like_sse(&body, Some(&content_type)) {
            let tools = CallerTools::from_body(chat_body);
            fold_chat_sse(&body, &reply.model_id, tools.as_ref())
                .map_err(|message| (502, message))?
        } else {
            TtValue::parse_bytes(&body)
                .map_err(|_| (502, "invalid upstream response".to_string()))?
        };
        let message = openai_completion_to_anthropic_message(&parsed, &reply.model_id);
        return Ok((
            "application/json".to_string(),
            message.to_json_string().into_bytes(),
        ));
    }
    let tools = CallerTools::from_body(chat_body);
    let mut encoder = AnthropicEncoder::new(&reply.model_id, tools);
    let mut out = String::new();
    let mut started = false;
    let mut failed: Option<String> = None;
    for frame in split_frames(&body) {
        let Some(data) = frame_data(&frame) else {
            continue;
        };
        if data == "[DONE]" {
            break;
        }
        let Ok(chunk) = TtValue::parse(&data) else {
            continue;
        };
        if !started {
            started = true;
            for frame in encoder.start() {
                out.push_str(&frame);
            }
        }
        if let Some(message) = chunk
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            failed = Some(message.to_string());
            break;
        }
        for frame in encoder.push(&chunk) {
            out.push_str(&frame);
        }
    }
    let _ = content_type;
    if !started {
        for frame in encoder.start() {
            out.push_str(&frame);
        }
    }
    let tail = match failed {
        Some(message) => encoder.fail(&message),
        None => encoder.finish(),
    };
    for frame in tail {
        out.push_str(&frame);
    }
    Ok(("text/event-stream".to_string(), out.into_bytes()))
}

/// `POST /v1/messages`: Anthropic request -> chat forward ->
/// Anthropic reply.
async fn messages(
    State(state): State<std::sync::Arc<AppState>>,
    caller_headers: HeaderMap,
    body: String,
) -> Response {
    let started = std::time::Instant::now();
    // CPU-bound parse/translation off the async workers.
    let parsed = tokio::task::spawn_blocking(move || {
        let value = TtValue::parse(&body).map_err(|_| "invalid JSON body".to_string())?;
        let envelope = parse_anthropic_request(&value);
        if envelope.get("ok").and_then(TtValue::as_bool) != Some(true) {
            let message = envelope
                .get("error")
                .and_then(|e| e.as_str())
                .unwrap_or("invalid request")
                .to_string();
            return Err(message);
        }
        let value = envelope.get("value").cloned().unwrap_or(TtValue::Null);
        let model = value
            .get("model")
            .and_then(|m| m.as_str())
            .unwrap_or_default()
            .to_string();
        let stream = value
            .get("stream")
            .and_then(TtValue::as_bool)
            .unwrap_or(false);
        let chat_body = value.get("chatBody").cloned().unwrap_or(TtValue::Null);
        Ok((model, stream, chat_body))
    })
    .await;
    let (model, stream, chat_body) = match parsed {
        Ok(Ok(parsed)) => parsed,
        Ok(Err(message)) => return anthropic_error_response(400, &message),
        Err(_) => return anthropic_error_response(500, "translation failed"),
    };
    let _ = &model;
    let reply = match forward_chat(&state, &caller_headers, &chat_body, "anthropic", started).await
    {
        Ok(reply) => reply,
        Err(e) => {
            let status = u16::try_from(e.status).unwrap_or(502);
            return anthropic_error_response(status, &e.message);
        }
    };
    let status = reply.status;
    let transformed =
        tokio::task::spawn_blocking(move || transform_anthropic_reply(&reply, &chat_body, stream))
            .await;
    match transformed {
        Ok(Ok((content_type, body))) => reply_response(status, Some(&content_type), body),
        Ok(Err((status, message))) => anthropic_error_response(status, &message),
        Err(_) => anthropic_error_response(500, "translation failed"),
    }
}

/// Forward-error shape for `/v1/responses` (the original's
/// `sendForwardError`): message/type/param/code/retryable.
fn responses_forward_error(status: i64, message: &str) -> Response {
    let error = client_error(status, "", message, 0);
    let body = json!({
        "error": {
            "message": message,
            "type": error.typ,
            "param": null,
            "code": error.code,
            "retryable": error.retryable,
        }
    });
    reply_response(
        u16::try_from(error.status).unwrap_or(502),
        Some("application/json"),
        body.to_string().into_bytes(),
    )
}

fn responses_err_body(status: u16, message: &str) -> Response {
    reply_response(
        status,
        Some("application/json"),
        err_body(message).to_json_string().into_bytes(),
    )
}

/// Raise a buffered chat reply to Responses shape: `RenderResponse`
/// JSON for non-streaming, Responses-encoder SSE for streaming. A
/// responses-wire reply is decoded to chat first; a forced-stream
/// SSE reply folds for a non-stream caller. `Err((status, message))`
/// for an upstream error reply or an unparseable body.
fn transform_responses_reply(
    reply: &UpstreamReply,
    chat_body: &TtValue,
    stream: bool,
) -> Result<(String, Vec<u8>), (u16, String)> {
    if !(200..300).contains(&reply.status) {
        let message = TtValue::parse_bytes(&reply.body)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "upstream error".to_string());
        return Err((reply.status, message));
    }
    let (content_type, body) = if reply.responses_wire {
        match decode_responses_reply(reply, stream) {
            Some(decoded) => decoded,
            None => (
                reply.content_type.clone().unwrap_or_default(),
                reply.body.clone(),
            ),
        }
    } else {
        (
            reply.content_type.clone().unwrap_or_default(),
            reply.body.clone(),
        )
    };
    if !stream {
        let parsed = if looks_like_sse(&body, Some(&content_type)) {
            let tools = CallerTools::from_body(chat_body);
            fold_chat_sse(&body, &reply.model_id, tools.as_ref())
                .map_err(|message| (502, message))?
        } else {
            TtValue::parse_bytes(&body)
                .map_err(|_| (502, "invalid upstream response".to_string()))?
        };
        let rendered = render_response(&parsed, &reply.model_id);
        return Ok((
            "application/json".to_string(),
            rendered.to_json_string().into_bytes(),
        ));
    }
    let tools = CallerTools::from_body(chat_body);
    let mut encoder = ResponsesEncoder::new(&reply.model_id, tools);
    let mut out = String::new();
    let mut started = false;
    let mut failed: Option<String> = None;
    for frame in split_frames(&body) {
        let Some(data) = frame_data(&frame) else {
            continue;
        };
        if data == "[DONE]" {
            continue;
        }
        let Ok(chunk) = TtValue::parse(&data) else {
            continue;
        };
        if !started {
            started = true;
            for frame in encoder.start() {
                out.push_str(&frame);
            }
        }
        let message = sse_error_message(&chunk);
        if !message.is_empty() {
            failed = Some(message);
            break;
        }
        for frame in encoder.push(&chunk) {
            out.push_str(&frame);
        }
    }
    if !started {
        for frame in encoder.start() {
            out.push_str(&frame);
        }
    }
    let tail = match failed {
        Some(message) => encoder.fail(&message),
        None => encoder.finish(),
    };
    for frame in tail {
        out.push_str(&frame);
    }
    Ok(("text/event-stream".to_string(), out.into_bytes()))
}

/// `POST /v1/responses`: Responses turn -> chat forward -> Responses
/// reply.
async fn responses(
    State(state): State<std::sync::Arc<AppState>>,
    caller_headers: HeaderMap,
    body: String,
) -> Response {
    let started = std::time::Instant::now();
    let parsed = tokio::task::spawn_blocking(move || {
        let value = TtValue::parse(&body).map_err(|_| "invalid JSON body".to_string())?;
        let envelope = router_translator::responses::parse_responses_turn(&value);
        if envelope.get("ok").and_then(TtValue::as_bool) != Some(true) {
            let message = envelope
                .get("error")
                .and_then(|e| e.as_str())
                .filter(|m| !m.is_empty())
                .unwrap_or("invalid request")
                .to_string();
            return Err(message);
        }
        Ok(envelope.get("value").cloned().unwrap_or(TtValue::Null))
    })
    .await;
    let turn = match parsed {
        Ok(Ok(turn)) => turn,
        Ok(Err(message)) => return responses_err_body(400, &message),
        Err(_) => return responses_err_body(500, "translation failed"),
    };
    let model = turn
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or_default()
        .to_string();
    let stream = turn
        .get("stream")
        .and_then(TtValue::as_bool)
        .unwrap_or(false);
    let catalog = fetch_catalog(&state).await;
    let supports_dev = catalog
        .iter()
        .find(|m| m.id == model)
        .is_some_and(|m| m.compat.supports_developer_role);
    let chat_body =
        tokio::task::spawn_blocking(move || responses_turn_to_chat_body(&turn, supports_dev)).await;
    let Ok(chat_body) = chat_body else {
        return responses_err_body(500, "translation failed");
    };
    let reply = match forward_chat(&state, &caller_headers, &chat_body, "responses", started).await
    {
        Ok(reply) => reply,
        Err(e) => return responses_forward_error(e.status, &e.message),
    };
    let status = reply.status;
    let transformed =
        tokio::task::spawn_blocking(move || transform_responses_reply(&reply, &chat_body, stream))
            .await;
    match transformed {
        Ok(Ok((content_type, body))) => reply_response(status, Some(&content_type), body),
        Ok(Err((status, message))) => responses_forward_error(i64::from(status), &message),
        Err(_) => responses_err_body(500, "translation failed"),
    }
}

/// Serve until the process is stopped.
///
/// # Errors
/// Returns the bind/serve IO error.
pub async fn serve(config: Config) -> Result<(), router_core::Error> {
    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    tracing::info!(bind = %config.bind, "9router-rs listening");
    axum::serve(
        listener,
        app(&config).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt as _;

    #[tokio::test]
    async fn healthz_is_ok() {
        let response = app(&Config::default())
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("router responds");
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn providers_expose_stored_config_without_key() {
        let mut config = Config::default();
        let (stored, invalid) = router_core::config_store::load_from_bytes(Some(
            br#"{"combos":[{"name":"fast","models":["big-pickle"]}],
                 "retry":{"maxRetries":5},"kiloApiKey":"secret-key"}"#,
        ));
        assert!(!invalid);
        config.stored = stored;
        let response = app(&config)
            .oneshot(
                Request::builder()
                    .uri("/api/providers")
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("router responds");
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let text = String::from_utf8(body.to_vec()).expect("utf8 body");
        assert!(text.contains(r#""name":"fast""#), "{text}");
        assert!(text.contains(r#""maxRetries":5"#), "{text}");
        assert!(text.contains(r#""kiloApiKeySet":true"#), "{text}");
        assert!(!text.contains("secret-key"), "{text}");
    }

    #[tokio::test]
    async fn dashboard_reads_and_admin_guard() {
        async fn get(
            config: &Config,
            uri: &str,
            peer: Option<std::net::SocketAddr>,
        ) -> (StatusCode, String) {
            let mut request = Request::builder().uri(uri);
            if let Some(addr) = peer {
                request = request.extension(ConnectInfo(addr));
            }
            let response = app(config)
                .oneshot(request.body(Body::empty()).expect("request builds"))
                .await
                .expect("router responds");
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body reads");
            (status, String::from_utf8(body.to_vec()).expect("utf8 body"))
        }
        let dir = std::env::temp_dir().join(format!("dashboard-reads-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(
            dir.join("config.json"),
            br#"{"port":20128,"combos":[{"name":"fast","models":["big-pickle"]}],"kiloApiKey":"secret-key"}"#,
        )
        .expect("config writes");
        std::fs::write(dir.join("9router-rs.log"), "one\ntwo\n").expect("log writes");
        let (stored, invalid) = router_core::config_store::load_from_bytes(Some(
            br#"{"port":20128,"combos":[{"name":"fast","models":["big-pickle"]}],"kiloApiKey":"secret-key"}"#,
        ));
        assert!(!invalid);
        let config = Config {
            data_dir: dir.clone(),
            stored,
            ..Config::default()
        };

        let loopback: std::net::SocketAddr = "127.0.0.1:5000".parse().expect("addr");
        let remote: std::net::SocketAddr = "192.168.1.9:5000".parse().expect("addr");

        let (status, text) = get(&config, "/health", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains(r#""catalogReady":false"#), "{text}");
        assert!(text.contains(r#""modelCount":10"#), "{text}");

        let (status, text) = get(&config, "/bansos-go/status", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains(r#""id":"zen","models":10"#), "{text}");
        assert!(!text.contains("secret-key"), "{text}");

        let (status, text) = get(&config, "/bansos-go/usage?window=today", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains(r#""totalRequests":0"#), "{text}");

        let (status, text) = get(&config, "/bansos-go/events?limit=5", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains(r#""events":[]"#), "{text}");

        // Admin reads: remote and missing peer fail closed.
        for peer in [Some(remote), None] {
            let (status, text) = get(&config, "/bansos-go/config", peer).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert!(text.contains("settings can only be changed"), "{text}");
        }
        let (status, text) = get(&config, "/bansos-go/config", Some(loopback)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains(r#""exists":true"#), "{text}");
        assert!(text.contains(r#""canRestart":false"#), "{text}");
        assert!(!text.contains("secret-key"), "{text}");

        let (status, text) = get(&config, "/bansos-go/logs?lines=1", Some(loopback)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains(r#""lines":["two"]"#), "{text}");

        let (status, text) = get(&config, "/bansos-go/doctor", Some(loopback)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains(r#""update":null"#), "{text}");
        assert!(text.contains(r#""harnesses":[]"#), "{text}");

        let (status, text) = get(&config, "/bansos-go/relay", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains(r#""locked":false"#), "{text}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn reply(status: u16, content_type: &str, body: &str, responses_wire: bool) -> UpstreamReply {
        UpstreamReply {
            status,
            content_type: Some(content_type.to_string()),
            headers: BTreeMap::new(),
            body: body.as_bytes().to_vec(),
            model_id: "big-pickle".to_string(),
            source: "zen".to_string(),
            responses_wire,
        }
    }

    #[test]
    fn responses_wire_reply_decodes_to_chat() {
        let request = TtValue::parse(r#"{"model":"big-pickle"}"#).expect("parse");
        let (status, content_type, body) = transform_chat_reply(
            reply(
                200,
                "application/json",
                r#"{"id":"resp_1","output":[{"type":"message","content":[{"type":"output_text","text":"hi"}]}],"usage":{"input_tokens":3,"output_tokens":1}}"#,
                true,
            ),
            &request,
        );
        assert_eq!(status, 200);
        assert_eq!(content_type.as_deref(), Some("application/json"));
        let text = String::from_utf8(body).expect("utf8");
        assert!(text.contains(r#""content":"hi""#), "{text}");
        assert!(text.contains(r#""prompt_tokens":3"#), "{text}");
    }

    #[test]
    fn streamed_chat_reply_filters_injected_tools() {
        let request = TtValue::parse(r#"{"model":"big-pickle","stream":true}"#).expect("parse");
        let body = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"shell\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n";
        let (_, _, body) =
            transform_chat_reply(reply(200, "text/event-stream", body, false), &request);
        let text = String::from_utf8(body).expect("utf8");
        assert!(!text.contains("shell"), "{text}");
        assert!(text.contains(r#""finish_reason":"stop""#), "{text}");
        assert!(text.contains("[DONE]"), "{text}");
    }

    #[test]
    fn anthropic_reply_shapes() {
        let chat_body = TtValue::parse(r#"{"model":"big-pickle","messages":[]}"#).expect("parse");
        let (content_type, body) = transform_anthropic_reply(
            &reply(
                200,
                "application/json",
                r#"{"id":"x","choices":[{"message":{"content":"yo"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#,
                false,
            ),
            &chat_body,
            false,
        )
        .expect("transform");
        assert_eq!(content_type, "application/json");
        let text = String::from_utf8(body).expect("utf8");
        assert!(text.contains(r#""type":"message""#), "{text}");
        assert!(text.contains(r#""text":"yo""#), "{text}");

        let chunk = "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let (content_type, body) = transform_anthropic_reply(
            &reply(200, "text/event-stream", chunk, false),
            &chat_body,
            true,
        )
        .expect("transform stream");
        assert_eq!(content_type, "text/event-stream");
        let text = String::from_utf8(body).expect("utf8");
        assert!(text.contains("event: message_start"), "{text}");
        assert!(text.contains("text_delta"), "{text}");
        assert!(text.contains("event: message_stop"), "{text}");
    }

    #[test]
    fn responses_reply_shapes() {
        let chat_body = TtValue::parse(r#"{"model":"big-pickle","messages":[]}"#).expect("parse");
        let (content_type, body) = transform_responses_reply(
            &reply(
                200,
                "application/json",
                r#"{"id":"x","choices":[{"message":{"content":"yo"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#,
                false,
            ),
            &chat_body,
            false,
        )
        .expect("transform");
        assert_eq!(content_type, "application/json");
        let text = String::from_utf8(body).expect("utf8");
        assert!(text.contains(r#""object":"response""#), "{text}");
        assert!(text.contains(r#""text":"yo""#), "{text}");

        let chunk = "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let (content_type, body) = transform_responses_reply(
            &reply(200, "text/event-stream", chunk, false),
            &chat_body,
            true,
        )
        .expect("transform stream");
        assert_eq!(content_type, "text/event-stream");
        let text = String::from_utf8(body).expect("utf8");
        assert!(text.contains("response.created"), "{text}");
        assert!(text.contains("hi"), "{text}");
        assert!(text.contains("response.completed"), "{text}");
    }

    #[tokio::test]
    async fn responses_rejects_bad_body() {
        for (body, needle) in [
            ("not json", "invalid JSON body"),
            (r#"{"input":"hi"}"#, "missing required field: model"),
            (r#"{"model":"m"}"#, "missing required field: input"),
        ] {
            let response = app(&Config::default())
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/v1/responses")
                        .body(Body::from(body))
                        .expect("request builds"),
                )
                .await
                .expect("router responds");
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body");
            let text = String::from_utf8(bytes.to_vec()).expect("utf8");
            assert!(text.contains(needle), "{text}");
            assert!(text.contains(r#"{"error":{"message":"#), "{text}");
        }
    }

    #[tokio::test]
    async fn messages_rejects_bad_body() {
        let response = app(&Config::default())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/messages")
                    .body(Body::from(r#"{"model":"m"}"#))
                    .expect("request builds"),
            )
            .await
            .expect("router responds");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let text = String::from_utf8(bytes.to_vec()).expect("utf8");
        assert!(
            text.contains("missing required field: max_tokens"),
            "{text}"
        );
        assert!(text.contains("invalid_request_error"), "{text}");
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one boot-contract pass over every read
    async fn dashboard_api_reads() {
        async fn get(config: &Config, uri: &str) -> (StatusCode, Value) {
            let response = app(config)
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .body(Body::empty())
                        .expect("request builds"),
                )
                .await
                .expect("router responds");
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body reads");
            (status, serde_json::from_slice(&body).expect("json body"))
        }
        let dir = std::env::temp_dir().join(format!("dashboard-api-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let config_text = br#"{"combos":[{"name":"fast","models":["big-pickle"]}],
            "kiloApiKey":"secret-key","custom":1,
            "localUpstreams":[{"name":"lab","baseUrl":"http://127.0.0.1:9","apiKey":"local-secret"}],
            "plugins":{"rtk":{"enabled":true,"level":"ultra"}}}"#;
        std::fs::write(dir.join("config.json"), config_text).expect("config writes");
        let (stored, invalid) = router_core::config_store::load_from_bytes(Some(config_text));
        assert!(!invalid);
        let config = Config {
            data_dir: dir.clone(),
            stored,
            ..Config::default()
        };

        let (status, view) = get(&config, "/api/settings").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view["custom"], json!(1));
        assert_eq!(view["rtkEnabled"], json!(true));
        assert_eq!(view["rtkIntensity"], json!("aggressive"));
        assert_eq!(view["hasPassword"], json!(false));
        assert!(view.get("kiloApiKey").is_none());
        assert!(view.get("localUpstreams").is_none());
        assert!(!view.to_string().contains("secret"));

        let (status, view) = get(&config, "/api/connections").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view.as_array().map(Vec::len), Some(2));
        assert_eq!(view[0]["provider"], json!("opencode"));
        assert!(
            view[0]["providerSpecificData"]["enabledModels"]
                .as_array()
                .is_some_and(|models| !models.is_empty())
        );
        assert!(!view.to_string().contains("secret"));

        let (status, view) = get(&config, "/api/providers/catalog").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view["sections"][0]["count"], json!(2));

        let (status, view) = get(&config, "/api/providers/client?pageSize=1&page=5").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view["pagination"]["page"], json!(2));
        assert_eq!(view["totals"]["eligibleConnections"], json!(2));

        let (status, view) = get(&config, "/api/combos").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view[0]["id"], json!("fast"));
        assert_eq!(view[0]["models"], json!(r#"["big-pickle"]"#));
        assert_eq!(view[0]["strategy"], json!("fallback"));

        for (uri, expected) in [
            ("/api/provider-nodes", json!({ "nodes": [] })),
            ("/api/keys", json!([])),
            (
                "/api/notifications?unread=1",
                json!({ "events": [], "unread": 0 }),
            ),
            (
                "/api/health",
                json!({ "status": "ok", "stall": { "count": 0, "maxMs": 0 } }),
            ),
        ] {
            let (status, view) = get(&config, uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert_eq!(view, expected, "{uri}");
        }

        let (status, view) = get(&config, "/api/version").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view["currentVersion"], json!(env!("CARGO_PKG_VERSION")));
        assert_eq!(view["hasUpdate"], json!(false));

        // Suggested-models validation never touches the network.
        let (status, view) = get(&config, "/api/providers/suggested-models").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(view["error"]["message"], json!("Missing url or type"));
        assert_eq!(view["error"]["code"], json!("bad_request"));
        let (status, view) = get(
            &config,
            "/api/providers/suggested-models?url=https%3A%2F%2Fexample.com%2Fmodels&type=bogus",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(view["error"]["message"], json!("Unknown filter type"));
        let (status, view) = get(
            &config,
            "/api/providers/suggested-models?url=https%3A%2F%2Fexample.com%2Fmodels&type=opencode-free",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view, json!({ "data": [] }));

        // /api/providers no longer leaks local upstream keys.
        let (status, view) = get(&config, "/api/providers").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view["config"]["localUpstreams"][0]["name"], json!("lab"));
        assert!(view["config"]["localUpstreams"][0].get("apiKey").is_none());
        assert!(!view.to_string().contains("local-secret"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
