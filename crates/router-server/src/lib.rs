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
//! Dashboard `/api/*` reads/writes are the framework-thin cores
//! in [`dashboard_api`], [`dashboard_usage`], [`dashboard_models`]
//! and [`dashboard_writes`] over the [`activity`] store; completed
//! forwards record activity there. The dashboard SPA itself is
//! the vendored 9router-go `web/` bundle served by [`web_ui`]
//! (embedded when `web/dist` exists at compile time, placeholder
//! otherwise). Serving is actix-web (all routes; migrated from
//! axum 2026-12-22 for its release cadence).

use std::collections::{BTreeMap, BTreeSet};

pub mod activity;
pub mod auth;
pub mod catalog_sync;
pub mod combo_exec;
pub mod dashboard;
pub mod dashboard_api;
pub mod dashboard_models;
pub mod dashboard_stub;
pub mod dashboard_usage;
pub mod dashboard_writes;
pub mod failover;
pub mod guardrails;
pub mod health;
pub mod keys;
pub mod proxy;
pub mod rtk;
pub mod tokensaver;
pub mod web_ui;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use actix_web::http::StatusCode;
use actix_web::http::header::{self, HeaderMap};
use actix_web::{App, HttpRequest, HttpResponse, HttpServer, Responder, web};
use router_core::Config;
use router_providers::kilo::{
    KILO_CATALOG_URL, KILO_CHAT_URL, KiloConfig, KiloIdentity, KiloPacer, kilo_classify_catalog,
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

/// Every handler answers this; alias keeps signatures terse.
type Response = HttpResponse;

/// JSON response body (200, `application/json`), the shape the
/// dashboard cores produce.
struct Json<T>(T);

impl Json<Value> {
    fn into_response(self) -> Response {
        HttpResponse::Ok()
            .content_type("application/json")
            .body(self.0.to_string())
    }
}

impl Responder for Json<Value> {
    type Body = actix_web::body::BoxBody;

    fn respond_to(self, _req: &HttpRequest) -> Response {
        self.into_response()
    }
}

/// Shared application state extractor: the one `Arc<AppState>`
/// created at startup, cloned into every worker (actix app data
/// is shared, never per-worker state).
struct State(std::sync::Arc<AppState>);

impl actix_web::FromRequest for State {
    type Error = actix_web::Error;
    type Future = std::future::Ready<Result<Self, Self::Error>>;

    fn from_request(req: &HttpRequest, _payload: &mut actix_web::dev::Payload) -> Self::Future {
        let state = req
            .app_data::<web::Data<std::sync::Arc<AppState>>>()
            .expect("app state registered")
            .get_ref()
            .clone();
        std::future::ready(Ok(Self(state)))
    }
}

/// Request URI extractor (query string access for the cores).
struct Uri(actix_web::http::Uri);

impl Uri {
    fn query(&self) -> Option<&str> {
        self.0.query()
    }
}

impl actix_web::FromRequest for Uri {
    type Error = actix_web::Error;
    type Future = std::future::Ready<Result<Self, Self::Error>>;

    fn from_request(req: &HttpRequest, _payload: &mut actix_web::dev::Payload) -> Self::Future {
        std::future::ready(Ok(Self(req.uri().clone())))
    }
}

/// Caller request headers, cloned out of the request.
#[derive(Clone)]
struct CallerHeaders(HeaderMap);

impl std::ops::Deref for CallerHeaders {
    type Target = HeaderMap;

    fn deref(&self) -> &HeaderMap {
        &self.0
    }
}

impl actix_web::FromRequest for CallerHeaders {
    type Error = actix_web::Error;
    type Future = std::future::Ready<Result<Self, Self::Error>>;

    fn from_request(req: &HttpRequest, _payload: &mut actix_web::dev::Payload) -> Self::Future {
        std::future::ready(Ok(Self(req.headers().clone())))
    }
}

struct AppState {
    store: tokio::sync::Mutex<ZenIdentityStore>,
    catalog: Mutex<Option<Vec<ModelDef>>>,
    /// Last successful catalog fetch (ms); 5-minute TTL mirrors
    /// upstream catalog cache (catalog-identity.ts loadLabs).
    catalog_fetched_ms: AtomicI64,
    catalog_ready: AtomicBool,
    catalog_refreshing: AtomicBool,
    kilo_config: KiloConfig,
    kilo_pacer: tokio::sync::Mutex<KiloPacer>,
    /// Live stored config; dashboard writes replace it and
    /// persist `config.json`, so combo/settings changes apply
    /// without a restart.
    stored: Mutex<router_core::config_store::StoredConfig>,
    /// Live user-pricing overlay (`userModelPricing` settings),
    /// parsed at boot and replaced on every persisted write so
    /// a settings change prices the next turn without restart.
    pricing: Mutex<router_core::pricing::UserPricing>,
    /// Live models.dev synced-catalog pricing snapshot +
    /// sync bookkeeping (`catalog_sync`); loaded from the
    /// cache at boot, refreshed in the background.
    synced: Mutex<catalog_sync::SyncedState>,
    /// Console log filter level set from the dashboard
    /// (`None` = derive from `RUST_LOG`).
    console_level: Mutex<Option<String>>,
    /// Console clear epoch: bumped on clear so SSE streams
    /// emit Go's `{"type":"clear"}` frame.
    console_clear_epoch: Mutex<u64>,
    /// Last catalog sync stamp/error for `catalogState`.
    catalog_sync: Mutex<(Option<String>, String)>,
    /// Cached version-check view + fetch stamp (ms).
    version_cache: Mutex<Option<(i64, Value)>>,
    cooldowns: Mutex<failover::Cooldowns>,
    /// Outbound proxy pool round-robin cursors + per-(provider, proxy) cooldowns.
    proxy_runtime: Mutex<proxy::ProxyRuntime>,
    /// Cached `wreq` clients keyed by proxy URL (bounded, 128 entries).
    proxy_clients: proxy::ClientCache,
    /// Round-robin combo rotation counters by combo name.
    combo_rotation: Mutex<std::collections::BTreeMap<String, usize>>,
    config_invalid: bool,
    config_file: std::path::PathBuf,
    data_dir: std::path::PathBuf,
    activity: Mutex<activity::ActivityStore>,
    /// Client-key store (1a-i); `None` + `keys_error` when the
    /// DB cannot open — keys routes then 500 honestly instead
    /// of bricking the whole server.
    keys: Mutex<Option<keys::KeyStore>>,
    keys_error: Option<String>,
    /// Per-IP failed-auth backoff (1a-ii; bounds in `keys`).
    auth_backoff: Mutex<keys::AuthBackoff>,
    /// Dashboard auth store (1a-iii); `None` + `auth_error`
    /// when the DB cannot open — dashboard + login then 503
    /// fail-closed, health and `/v1` untouched.
    auth: Mutex<Option<auth::AuthStore>>,
    auth_error: Option<String>,
    /// Failed dashboard-login backoff (separate from the
    /// client-key backoff; bounds in `auth`).
    login_backoff: Mutex<auth::LoginBackoff>,
    /// Argon2 verify/hash concurrency bound (2): excess
    /// login attempts answer 429 without verifying.
    verify_semaphore: std::sync::Arc<tokio::sync::Semaphore>,
    /// Effective bind IP (require-login-off refusal and
    /// restart-refusal warnings key off it).
    bind_ip: std::net::IpAddr,
    /// Smart-router session pins (`combo:session`, TTL/cap in
    /// `combo_exec::SmartSticky`).
    smart_sticky: Mutex<combo_exec::SmartSticky>,
    /// Guardrails policy/audit store (inbound enforcement). When
    /// the DB cannot open this is `None` with
    /// `guardrails_error` set: dashboard routes then 500
    /// honestly and the inbound tap fails open.
    guardrails: Mutex<Option<guardrails::Store>>,
    guardrails_error: Option<String>,
    /// Credential vault (1b); rotate swaps the master key.
    vault: Mutex<router_core::vault::Vault>,
}

/// Clone of the live stored config (dashboard writes swap
/// it under the lock; readers take a snapshot).
fn stored_snapshot(state: &AppState) -> router_core::config_store::StoredConfig {
    state.stored.lock().map_or_else(
        |_| router_core::config_store::default_config(),
        |g| g.clone(),
    )
}

/// Build the shared state (once; every actix worker clones the
/// same `Arc`, so catalog/cooldowns/activity/config swaps are
/// process-wide exactly as before the migration).
fn build_state(config: &Config) -> std::sync::Arc<AppState> {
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
    // Fresh-install reading BEFORE keys/activity creation
    // below would make every install look existing.
    let fresh = auth::fresh_install(&config.data_dir);
    let (auth_store, auth_error) = match auth::AuthStore::open(&config.data_dir, Some(fresh)) {
        Ok(store) => (Some(store), None),
        Err(error) => (None, Some(error)),
    };
    let (keys_store, keys_error) = match keys::KeyStore::open(&config.data_dir) {
        Ok(store) => (Some(store), None),
        Err(error) => (None, Some(error)),
    };
    let (guardrails_store, guardrails_error) = match guardrails::Store::open(&config.data_dir) {
        Ok(store) => {
            // Audit retention on serve-open (best-effort,
            // fail-open; count only, never matched text).
            match store.prune_logs_at(now_ms()) {
                Ok(pruned) if pruned > 0 => {
                    tracing::info!(pruned, "guardrails audit retention pruned rows");
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, "guardrails audit retention prune failed");
                }
            }
            (Some(store), None)
        }
        Err(error) => (None, Some(error)),
    };
    std::sync::Arc::new(AppState {
        store: tokio::sync::Mutex::new(ZenIdentityStore::new(config.data_dir.clone())),
        catalog: Mutex::new(None),
        catalog_fetched_ms: AtomicI64::new(0),
        kilo_pacer: tokio::sync::Mutex::new(KiloPacer::new(kilo_config.pace_ms)),
        kilo_config,
        stored: Mutex::new(config.stored.clone()),
        pricing: Mutex::new(pricing_overlay_from_raw(&raw_config_map(&config.stored))),
        synced: Mutex::new(catalog_sync::load_cache(&config.data_dir)),
        console_level: Mutex::new(None),
        console_clear_epoch: Mutex::new(0),
        catalog_sync: Mutex::new((None, String::new())),
        version_cache: Mutex::new(None),
        cooldowns: Mutex::new(failover::Cooldowns::new()),
        proxy_runtime: Mutex::new(proxy::ProxyRuntime::default()),
        proxy_clients: proxy::ClientCache::default(),
        combo_rotation: Mutex::new(std::collections::BTreeMap::new()),
        config_invalid: config.config_invalid,
        config_file: router_core::config_store::config_file(&config.data_dir),
        data_dir: config.data_dir.clone(),
        catalog_ready: AtomicBool::new(false),
        catalog_refreshing: AtomicBool::new(false),
        activity: Mutex::new(activity::ActivityStore::open(&config.data_dir)),
        keys: Mutex::new(keys_store),
        keys_error,
        auth_backoff: Mutex::new(keys::AuthBackoff::new()),
        auth: Mutex::new(auth_store),
        auth_error,
        login_backoff: Mutex::new(auth::LoginBackoff::new()),
        verify_semaphore: std::sync::Arc::new(tokio::sync::Semaphore::new(2)),
        bind_ip: config.bind.ip(),
        smart_sticky: Mutex::new(combo_exec::SmartSticky::new()),
        guardrails: Mutex::new(guardrails_store),
        guardrails_error,
        vault: Mutex::new(config.vault.clone()),
    })
}

/// One resource with its method routes.
macro_rules! route {
    // GET routes also answer HEAD (axum parity; actix strips
    // the body at the HTTP layer).
    ($cfg:expr, $path:expr, get $handler:expr $(, $method:ident $rest:expr)* $(,)?) => {
        $cfg.service(
            web::resource($path)
                .route(web::get().to($handler))
                .route(web::head().to($handler))
                $(.route(web::$method().to($rest)))*,
        );
    };
    ($cfg:expr, $path:expr, $($method:ident $handler:expr),+ $(,)?) => {
        $cfg.service(
            web::resource($path)
                $(.route(web::$method().to($handler)))+,
        );
    };
}

/// The whole route table (actix). Trailing-slash variants are
/// registered explicitly, matching the original's
/// trim-trailing-slash routing.
fn routes(cfg: &mut web::ServiceConfig) {
    // Dashboard gate (1a-iii) wraps the whole table so every
    // construction path (serve, tests) gets the same gate.
    cfg.service(
        web::scope("")
            .wrap(actix_web::middleware::from_fn(dashboard_gate))
            .configure(route_table),
    );
}

#[allow(clippy::too_many_lines)] // route table
fn route_table(cfg: &mut web::ServiceConfig) {
    // Body cap parity with the axum `String` extractor default
    // (2MiB) plus multipart overhead for the 2MiB logo cap;
    // actix's own default is 256KiB.
    cfg.app_data(web::PayloadConfig::new(2 * 1024 * 1024 + 256 * 1024));
    route!(cfg, "/api/providers", get providers);
    // 9router-go healthH: GET + OPTIONS preflight only.
    for path in ["/health", "/health/", "/api/health", "/api/health/"] {
        cfg.service(
            web::resource(path)
                .route(web::get().to(health))
                .route(web::head().to(health))
                .route(
                    web::route()
                        .method(actix_web::http::Method::OPTIONS)
                        .to(health_preflight),
                ),
        );
    }
    route!(cfg, "/api/settings", get api_settings, put api_settings_write, patch api_settings_write);
    route!(cfg, "/api/settings/", get api_settings, put api_settings_write, patch api_settings_write);
    route!(cfg, "/api/connections", get api_connections, post api_gap_custom);
    route!(cfg, "/api/connections/", get api_connections);
    route!(cfg, "/api/providers/catalog", get api_providers_catalog);
    route!(cfg, "/api/providers/catalog/", get api_providers_catalog);
    route!(cfg, "/api/providers/client", get api_providers_client);
    route!(cfg, "/api/providers/client/", get api_providers_client);
    route!(cfg, "/api/providers/suggested-models", get api_suggested_models);
    route!(cfg, "/api/providers/suggested-models/", get api_suggested_models);
    route!(cfg, "/api/combos", get api_combos, post api_combo_create);
    route!(cfg, "/api/combos/", get api_combos, post api_combo_create);
    route!(cfg, "/api/combos/reconcile", post api_combo_reconcile);
    route!(cfg, "/api/combos/{id}", put api_combo_update, delete api_combo_delete);
    route!(cfg, "/api/combos/{id}/smart/preview", post api_combo_preview);
    route!(cfg, "/api/combos/{id}/smart/load", post api_combo_load);
    route!(cfg, "/api/playground/chat", post api_playground_chat);
    // Tokensaver: caveman test/preview (T1a) and the RTK
    // test/filters engine routes (T1b), dashboard-gated.
    route!(cfg, "/api/tokensaver/caveman/test", post api_caveman_test);
    route!(cfg, "/api/tokensaver/caveman/test/", post api_caveman_test);
    route!(cfg, "/api/tokensaver/rtk/test", post api_rtk_test);
    route!(cfg, "/api/tokensaver/rtk/test/", post api_rtk_test);
    route!(cfg, "/api/tokensaver/rtk/filters", get api_rtk_filters);
    route!(cfg, "/api/tokensaver/rtk/filters/", get api_rtk_filters);
    // Guardrails: policy CRUD + audit logs/stats
    // (dashboard-gated like keys; inbound warn/mask/block
    // enforces for global/apikey, effectiveAction reports
    // it, provider/model/chain stored-not-resolved).
    route!(cfg, "/api/guardrails/policies", get api_guardrails, post api_guardrails);
    route!(cfg, "/api/guardrails/policies/", get api_guardrails, post api_guardrails);
    route!(cfg, "/api/guardrails/policies/{id}", put api_guardrails_id, delete api_guardrails_id);
    route!(cfg, "/api/guardrails/logs", get api_guardrails);
    route!(cfg, "/api/guardrails/logs/", get api_guardrails);
    route!(cfg, "/api/guardrails/stats", get api_guardrails);
    route!(cfg, "/api/guardrails/stats/", get api_guardrails);
    route!(cfg, "/api/vault/status", get api_vault_status);
    route!(cfg, "/api/vault/status/", get api_vault_status);
    route!(cfg, "/api/vault/rotate", post api_vault_rotate);
    route!(cfg, "/api/vault/rotate/", post api_vault_rotate);
    route!(cfg, "/api/system/restart", post api_system_restart);
    route!(cfg, "/api/provider-nodes", get api_provider_nodes, post api_gap_custom);
    route!(cfg, "/api/provider-nodes/", get api_provider_nodes);
    route!(cfg, "/api/keys", get api_keys, post api_keys_create);
    route!(cfg, "/api/keys/", get api_keys, post api_keys_create);
    // Static segments before /api/keys/{id} (Go route order).
    route!(cfg, "/api/keys/bulk", delete api_keys_bulk_delete);
    route!(cfg, "/api/keys/import", post api_keys_import);
    route!(cfg, "/api/keys/{id}", put api_keys_update, delete api_keys_delete);
    route!(cfg, "/api/keys/{id}/toggle", put api_keys_toggle);
    route!(cfg, "/api/keys/{id}/rotate", post api_keys_rotate);
    route!(cfg, "/api/keys/{id}/reset-quota", post api_keys_reset_quota);
    route!(cfg, "/api/keys/{id}/models", get api_keys_models, put api_keys_models);
    route!(cfg, "/api/keys/{id}/budget", get api_keys_budget);
    route!(cfg, "/api/plans", get api_plans, post api_plans);
    route!(cfg, "/api/plans/{id}", get api_plans, put api_plans, delete api_plans);
    route!(cfg, "/api/plans/{id}/keys", get api_plans);
    route!(cfg, "/api/notifications", get api_notifications, post api_notifications_post);
    route!(cfg, "/api/notifications/", get api_notifications);
    route!(cfg, "/api/version", get api_version);
    route!(cfg, "/api/version/", get api_version);
    route!(cfg, "/api/usage/stats", get api_usage_stats);
    route!(cfg, "/api/usage/stats/", get api_usage_stats);
    route!(cfg, "/api/usage/chart", get api_usage_chart);
    route!(cfg, "/api/usage/chart/", get api_usage_chart);
    route!(cfg, "/api/usage/dashboard", get api_usage_dashboard);
    route!(cfg, "/api/usage/dashboard/", get api_usage_dashboard);
    route!(cfg, "/api/usage/api-keys", get api_usage_api_keys);
    route!(cfg, "/api/usage/api-keys/", get api_usage_api_keys);
    route!(cfg, "/api/usage/request-details", get api_request_details);
    route!(cfg, "/api/usage/request-details/", get api_request_details);
    route!(cfg, "/api/usage/request-details/{id}", get api_request_detail);
    route!(cfg, "/api/usage/stream", get api_usage_stream);
    route!(cfg, "/api/usage/{connection_id}", get api_connection_usage);
    route!(cfg, "/api/cache", get api_cache, delete api_cache_delete);
    route!(cfg, "/api/cache/", get api_cache, delete api_cache_delete);
    route!(cfg, "/api/cache/entries", get api_cache_entries, delete api_cache_entry_delete);
    route!(cfg, "/api/cache/entries/", get api_cache_entries, delete api_cache_entry_delete);
    route!(cfg, "/api/analytics/compression", get api_compression);
    route!(cfg, "/api/analytics/compression/", get api_compression);
    route!(cfg, "/api/models", get api_models_list);
    route!(cfg, "/api/models/", get api_models_list);
    route!(cfg, "/api/models/inventory", get api_models_inventory);
    route!(cfg, "/api/models/inventory/", get api_models_inventory);
    route!(cfg, "/api/models/routable", get api_models_routable);
    route!(cfg, "/api/models/routable/", get api_models_routable);
    route!(cfg, "/api/models/meta", get api_models_meta);
    route!(cfg, "/api/models/meta/", get api_models_meta);
    route!(cfg, "/api/models/disabled", get api_models_disabled);
    route!(cfg, "/api/models/disabled/", get api_models_disabled);
    route!(cfg, "/api/models/disabled/{provider}", put api_models_disabled_write);
    route!(cfg, "/api/models/auto-disable", post api_models_auto_disable);
    route!(cfg, "/api/models/alias", get api_models_alias, put api_models_alias_write, delete api_models_alias_delete);
    route!(cfg, "/api/models/alias/", get api_models_alias, put api_models_alias_write, delete api_models_alias_delete);
    route!(cfg, "/api/models/custom", get api_models_custom, post api_models_custom_write);
    route!(cfg, "/api/models/custom/", get api_models_custom, post api_models_custom_write);
    route!(cfg, "/api/models/custom/{key}", delete api_models_custom_delete);
    route!(cfg, "/api/providers/{provider}/models", get api_provider_models, delete api_provider_models_delete);
    route!(cfg, "/api/models/deprecations", get api_models_deprecations);
    route!(cfg, "/api/models/deprecations/", get api_models_deprecations);
    route!(cfg, "/api/models/health", get api_models_health, put api_models_health_write);
    route!(cfg, "/api/models/health/", get api_models_health, put api_models_health_write);
    route!(cfg, "/api/models/caps", get api_models_caps);
    route!(cfg, "/api/models/caps/", get api_models_caps);
    route!(cfg, "/api/models/route-check", get api_models_route_check);
    route!(cfg, "/api/models/route-check/", get api_models_route_check);
    route!(cfg, "/api/translator/console-logs", get api_console_logs, delete api_console_clear);
    route!(cfg, "/api/translator/console-logs/", get api_console_logs, delete api_console_clear);
    route!(cfg, "/api/translator/console-logs/level", get api_console_level, put api_console_level_write);
    route!(cfg, "/api/translator/console-logs/stream", get api_console_stream);
    route!(cfg, "/api/model-breakers", get api_model_breakers);
    route!(cfg, "/api/model-breakers/", get api_model_breakers);
    route!(cfg, "/api/model-breakers/reset", post api_breakers_reset_all);
    route!(cfg, "/api/model-breakers/{provider}/{model}/reset", post api_breaker_reset);
    route!(cfg, "/api/settings/require-login", get require_login);
    route!(cfg, "/api/auth/status", get auth_status);
    route!(cfg, "/api/auth/login", post api_auth_login);
    route!(cfg, "/api/auth/logout", post api_auth_logout);
    route!(cfg, "/api/setup", get api_setup_get, post api_setup_post);
    route!(cfg, "/api/setup/", get api_setup_get, post api_setup_post);
    route!(cfg, "/api/security/lockouts", get api_lockouts, post api_lockouts_unlock);
    route!(cfg, "/api/auth/totp", get api_totp_get, post api_totp_post);
    // Stub sweep routes.
    route!(cfg, "/api/connections/{id}", put api_connection_update, delete api_gap_custom);
    route!(cfg, "/api/connections/{id}/test", post api_connection_test);
    route!(cfg, "/api/connections/{id}/reorder", post api_connection_reorder);
    route!(cfg, "/api/providers/validate", post api_provider_validate);
    route!(cfg, "/api/providers/{id}", put api_connection_update, delete api_gap_custom);
    route!(cfg, "/api/providers/{id}/test", post api_connection_test);
    route!(cfg, "/api/providers/{id}/reorder", post api_connection_reorder);
    route!(cfg, "/api/providers/{id}/overrides", get api_overrides_get, put api_overrides_put);
    route!(cfg, "/api/providers/{id}/models/{model}/caps", get api_caps_get, put api_caps_put);
    route!(cfg, "/api/combos/{id}/test-models", post api_combo_test_models);
    route!(cfg, "/api/provider-nodes/validate", post api_node_validate);
    route!(cfg, "/api/provider-nodes/availability", post api_node_availability);
    route!(cfg, "/api/provider-nodes/{id}", put api_gap_custom, delete api_gap_custom);
    route!(cfg, "/api/provider-nodes/{id}/limits", put api_gap_custom);
    route!(cfg, "/api/provider-nodes/{id}/quota/reset", post api_gap_custom);
    route!(cfg, "/api/models/test", post api_model_test);
    route!(cfg, "/api/models/sync", post api_models_sync);
    route!(cfg, "/api/models/live-catalog/refresh", post api_live_catalog_refresh);
    route!(cfg, "/api/version/check", get api_version_check);
    route!(cfg, "/api/changelog", get api_changelog);
    route!(cfg, "/changelog", get api_changelog);
    route!(cfg, "/api/version/update", post api_gap_version);
    route!(cfg, "/api/version/shutdown", post api_gap_version);
    route!(cfg, "/api/settings/database", get api_database_export, post api_database_import);
    route!(cfg, "/api/settings/database/stats", get api_database_stats);
    route!(cfg, "/api/settings/database/prune", post api_database_prune);
    route!(cfg, "/api/settings/database/prune-usage", post api_database_prune_usage);
    route!(cfg, "/api/settings/database/vacuum", post api_database_vacuum);
    route!(cfg, "/api/settings/currency/refresh", post api_currency_refresh);
    route!(cfg, "/api/settings/logo", post api_logo_upload);
    route!(cfg, "/uploads/{name}", get api_logo_serve);
    route!(cfg, "/api/proxy-pools", get api_proxy_pools, post api_proxy_pool_create);
    route!(cfg, "/api/proxy-pools/", get api_proxy_pools, post api_proxy_pool_create);
    route!(cfg, "/api/proxy-pools/test-all", get api_proxy_pool_test_all_status, post api_proxy_pool_test_all);
    route!(cfg, "/api/proxy-pools/{id}", put api_proxy_pool_update, delete api_proxy_pool_delete);
    route!(cfg, "/api/proxy-pools/{id}/test", post api_proxy_pool_test);
    route!(cfg, "/api/proxy-pools/{id}/deploy", post api_gap_proxy);
    route!(cfg, "/api/settings/proxy-test", post api_settings_proxy_test);
    route!(cfg, "/api/jailbreak/models/catalog", get api_jailbreak_catalog);
    route!(cfg, "/api/tunnel/status", get api_tunnel_status);
    route!(cfg, "/api/tunnel/enable", post api_gap_tunnel);
    route!(cfg, "/api/tunnel/disable", post api_gap_tunnel);
    route!(cfg, "/api/tunnel/repair-origin", post api_gap_tunnel);
    route!(cfg, "/api/tunnel/tailscale-check", get api_tailscale_check);
    route!(cfg, "/api/tunnel/tailscale-enable", post api_gap_tunnel);
    route!(cfg, "/api/tunnel/tailscale-disable", post api_gap_tunnel);
    route!(cfg, "/v1/models", get models);
    route!(cfg, "/v1/chat/completions", post chat_completions);
    route!(cfg, "/v1/messages", post messages);
    route!(cfg, "/v1/responses", post responses);
    route!(cfg, "/responses", post responses);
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
        route!(cfg, path, get web_ui::serve);
    }
    for path in [
        "/dashboard/{rest:.*}",
        "/media-providers/{rest:.*}",
        "/assets/{rest:.*}",
        "/providers/{rest:.*}",
        "/icons/{rest:.*}",
    ] {
        route!(cfg, path, get web_ui::serve);
    }
    // Unknown paths: bare 404, the pre-migration shape (this
    // also answers the removed `/bansos-go/*` reads).
    cfg.service(web::resource("/{tail:.*}").route(web::to(not_found)));
}

async fn not_found() -> Response {
    HttpResponse::NotFound().finish()
}

/// Request tracing (the tower-http `TraceLayer` equivalent):
/// one info line per completed request. The path is logged
/// without the query string, so a stream query key
/// (`?key=…`) can never reach the log file or the dashboard
/// console that tails it (Pax 1a-ii blocker; probe-grepped).
/// No CORS layer existed before the migration, so none is
/// added here.
async fn trace(
    req: actix_web::dev::ServiceRequest,
    next: actix_web::middleware::Next<actix_web::body::BoxBody>,
) -> Result<actix_web::dev::ServiceResponse<actix_web::body::BoxBody>, actix_web::Error> {
    let started = std::time::Instant::now();
    let method = req.method().clone();
    let path = req.path().to_string();
    let response = next.call(req).await?;
    tracing::info!(
        %method,
        path,
        status = response.status().as_u16(),
        latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "request"
    );
    Ok(response)
}

// ---------- dashboard auth (1a-iii) ----------

/// Flat `{error: ...}` body (Go auth handler shape).
fn flat_error_response(status: u16, message: &str) -> Response {
    reply_response(
        status,
        Some("application/json"),
        json!({ "error": message }).to_string().into_bytes(),
    )
}

/// Go `WriteJSONError` envelope (gate/settings shape).
fn envelope_error_response(status: u16, message: &str) -> Response {
    let (typ, code) = match status {
        400 => ("invalid_request_error", "bad_request"),
        401 => ("authentication_error", "invalid_api_key"),
        403 => ("permission_error", "forbidden"),
        409 => ("invalid_request_error", "conflict"),
        429 => ("rate_limit_error", "rate_limit_exceeded"),
        501 => ("invalid_request_error", "not_implemented"),
        503 => ("server_error", "service_unavailable"),
        _ => ("server_error", "internal_server_error"),
    };
    reply_response(
        status,
        Some("application/json"),
        json!({"error": {"message": message, "type": typ, "code": code}})
            .to_string()
            .into_bytes(),
    )
}

/// JSON response with optional session cookie, `no-store`
/// (auth responses) and `Retry-After` (lockout).
#[allow(clippy::needless_pass_by_value)] // body consumed by serialization convention
fn auth_json_response(
    status: u16,
    body: Value,
    cookie: Option<String>,
    retry_after: Option<u64>,
) -> Response {
    let mut response = reply_response(
        status,
        Some("application/json"),
        body.to_string().into_bytes(),
    );
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    if let Some(cookie) = cookie
        && let Ok(value) = header::HeaderValue::from_str(&cookie)
    {
        headers.insert(header::SET_COOKIE, value);
    }
    if let Some(retry) = retry_after
        && let Ok(value) = header::HeaderValue::from_str(&retry.to_string())
    {
        headers.insert(header::RETRY_AFTER, value);
    }
    response
}

fn header_str<'a>(req: &'a HttpRequest, name: &str) -> Option<&'a str> {
    req.headers().get(name).and_then(|v| v.to_str().ok())
}

fn peer_ip(req: &HttpRequest) -> Option<std::net::IpAddr> {
    req.peer_addr().map(|addr| addr.ip())
}

fn request_is_local(req: &HttpRequest) -> bool {
    peer_ip(req).is_some_and(keys::is_loopback)
}

fn cookie_secure_for(req: &HttpRequest) -> bool {
    auth::cookie_secure(peer_ip(req), header_str(req, "x-forwarded-proto"))
}

/// Auth snapshot, or the fail-closed 503 (corrupt store).
fn auth_snapshot(state: &AppState) -> Result<auth::AuthSnapshot, Box<Response>> {
    let unavailable = |reason: &str| {
        Box::new(envelope_error_response(
            503,
            &format!("dashboard auth store unavailable: {reason}"),
        ))
    };
    match state.auth.lock() {
        Ok(guard) => match guard.as_ref() {
            Some(store) => store.snapshot().map_err(|e| unavailable(&e)),
            None => Err(unavailable(
                state.auth_error.as_deref().unwrap_or("unknown error"),
            )),
        },
        Err(_) => Err(unavailable("auth store lock poisoned")),
    }
}

fn session_token(req: &HttpRequest) -> Option<String> {
    auth::cookie_value(header_str(req, "cookie"), auth::COOKIE_NAME)
        .filter(|token| !token.is_empty())
}

fn has_valid_session(state: &AppState, req: &HttpRequest) -> bool {
    let Some(token) = session_token(req) else {
        return false;
    };
    state.auth.lock().is_ok_and(|guard| {
        guard
            .as_ref()
            .is_some_and(|store| store.session_valid(&token, now_ms()))
    })
}

/// Mint a session and render its cookie (TTL from the
/// stored `sessionTimeout`).
fn issue_session_cookie(state: &AppState, req: &HttpRequest) -> Option<String> {
    let ttl_ms = auth::session_ttl_ms(
        fresh_raw(state)
            .get("sessionTimeout")
            .and_then(Value::as_str),
    );
    let token = state.auth.lock().ok().and_then(|mut guard| {
        guard
            .as_mut()
            .and_then(|store| store.create_session(now_ms(), ttl_ms).ok())
    })?;
    Some(auth::session_cookie(
        &token,
        ttl_ms.map(|ttl| ttl / 1000),
        cookie_secure_for(req),
    ))
}

/// Open-access auto-session: while login is off (or an
/// existing install is undecided) the always-protected
/// routes still demand a session (Go parity), so a loopback
/// status/require-login read mints one for the operator's
/// browser. Loopback peer + loopback Host only; turning
/// login on revokes these, so one can never bypass a later
/// password. Returns the cookie to set, if minted.
fn maybe_auto_session(
    state: &AppState,
    req: &HttpRequest,
    snapshot: auth::AuthSnapshot,
) -> Option<String> {
    if !snapshot.open_access() || has_valid_session(state, req) {
        return None;
    }
    if !request_is_local(req) || !header_str(req, "host").is_some_and(keys::host_is_loopback) {
        return None;
    }
    issue_session_cookie(state, req)
}

fn csrf_ok_for(req: &HttpRequest) -> bool {
    auth::csrf_ok(
        header_str(req, "host"),
        header_str(req, "origin"),
        header_str(req, "referer"),
        header_str(req, "sec-fetch-site"),
    )
}

fn loopback_guard_ok(req: &HttpRequest) -> bool {
    keys::guard(
        peer_ip(req),
        header_str(req, "host"),
        header_str(req, "origin"),
        header_str(req, "referer"),
        header_str(req, "sec-fetch-site"),
    )
    .is_ok()
}

/// Dashboard gate middleware (deny-default `/api/*`):
/// public routes pass, engine lanes are untouched, normal
/// dashboard routes need a session once login is on,
/// always-protected routes need one even when it is off
/// (storage-maintenance trio excepted login-off, Go
/// parity), database export/import take a session or the
/// login-off loopback guard (plus the export password
/// header path), and `/dashboard/*` pages bounce to
/// `/login`. A client key never counts here; a session
/// never counts on `/v1`. Mutating dashboard requests are
/// CSRF-checked (Origin/Referer/Sec-Fetch vs Host).
async fn dashboard_gate(
    req: actix_web::dev::ServiceRequest,
    next: actix_web::middleware::Next<actix_web::body::BoxBody>,
) -> Result<actix_web::dev::ServiceResponse<actix_web::body::BoxBody>, actix_web::Error> {
    let path = req.path().to_string();
    let class = auth::classify(&path);
    let mutating = matches!(
        *req.method(),
        actix_web::http::Method::POST
            | actix_web::http::Method::PUT
            | actix_web::http::Method::PATCH
            | actix_web::http::Method::DELETE
    );
    let deny = |req: actix_web::dev::ServiceRequest, response: Response| {
        Ok(req.into_response(response).map_into_boxed_body())
    };
    match class {
        auth::RouteClass::Engine | auth::RouteClass::Other => return next.call(req).await,
        auth::RouteClass::Public => {
            // Login/setup/logout mutations are CSRF-checked
            // even though they are sessionless.
            let auth_mutation = matches!(
                path.trim_end_matches('/'),
                "/api/auth/login" | "/api/auth/logout" | "/api/setup"
            );
            if mutating && auth_mutation && !csrf_ok_for(req.request()) {
                return deny(
                    req,
                    flat_error_response(403, "Cross-site request is prohibited"),
                );
            }
            return next.call(req).await;
        }
        _ => {}
    }
    let Some(state) = req
        .app_data::<web::Data<std::sync::Arc<AppState>>>()
        .map(|data| data.get_ref().clone())
    else {
        return next.call(req).await;
    };
    let snapshot = match auth_snapshot(&state) {
        Ok(snapshot) => snapshot,
        Err(response) => return deny(req, *response),
    };
    let session = has_valid_session(&state, req.request());
    if class == auth::RouteClass::DashboardPage {
        if (snapshot.gate_requires_session() || snapshot.require_login()) && !session {
            let mut response = HttpResponse::Found();
            response.insert_header((header::LOCATION, "/login"));
            return deny(req, response.finish());
        }
        return next.call(req).await;
    }
    if mutating && !csrf_ok_for(req.request()) {
        return deny(
            req,
            envelope_error_response(403, "Cross-site request is prohibited"),
        );
    }
    let allowed = match class {
        auth::RouteClass::Dashboard => !snapshot.gate_requires_session() || session,
        auth::RouteClass::AlwaysProtected => session,
        auth::RouteClass::StorageMaintenance => session || !snapshot.gate_requires_session(),
        auth::RouteClass::Database => {
            session
                || (!snapshot.gate_requires_session() && loopback_guard_ok(req.request()))
                // Export password-header path (Go): admitted
                // to the handler, which re-verifies the value.
                || (*req.method() == actix_web::http::Method::GET
                    && header_str(req.request(), "x-9r-password")
                        .is_some_and(|v| !v.is_empty()))
        }
        _ => true,
    };
    if allowed {
        next.call(req).await
    } else {
        let message = if class == auth::RouteClass::Dashboard {
            "Unauthorized: dashboard session required"
        } else {
            "Unauthorized: admin session required"
        };
        deny(req, envelope_error_response(401, message))
    }
}

async fn require_login(req: HttpRequest, State(state): State) -> Response {
    let snapshot = match auth_snapshot(&state) {
        Ok(snapshot) => snapshot,
        Err(response) => return *response,
    };
    let cookie = maybe_auto_session(&state, &req, snapshot);
    let authenticated = has_valid_session(&state, &req) || snapshot.open_access();
    auth_json_response(
        200,
        json!({
            "requireLogin": snapshot.require_login(),
            "tunnelDashboardAccess": false,
            "tunnelUrl": "",
            "tailscaleUrl": "",
            "authenticated": authenticated,
        }),
        cookie,
        None,
    )
}

async fn auth_status(req: HttpRequest, State(state): State) -> Response {
    let snapshot = match auth_snapshot(&state) {
        Ok(snapshot) => snapshot,
        Err(response) => return *response,
    };
    let cookie = maybe_auto_session(&state, &req, snapshot);
    let authenticated = has_valid_session(&state, &req) || snapshot.open_access();
    auth_json_response(
        200,
        auth::status_view(
            snapshot,
            authenticated,
            request_is_local(&req),
            &fresh_raw(&state),
        ),
        cookie,
        None,
    )
}

async fn api_setup_get(req: HttpRequest, State(state): State) -> Response {
    let snapshot = match auth_snapshot(&state) {
        Ok(snapshot) => snapshot,
        Err(response) => return *response,
    };
    auth_json_response(
        200,
        json!({
            "status": snapshot.state == auth::SetupState::Undecided && snapshot.fresh,
            "databaseType": "sqlite",
            "requestIsLocal": request_is_local(&req),
        }),
        None,
        None,
    )
}

/// Best-effort personal-mode nav hide after the auth
/// commit (Go `advancedMode: false`): failure never
/// un-decides setup.
fn apply_personal_nav(state: &AppState) {
    let mut raw = fresh_raw(state);
    raw.insert(
        "navVisibility".to_string(),
        json!({"hidden": ["plans", "jailbreak"]}),
    );
    if let Err(response) = persist_raw(state, &raw) {
        tracing::warn!("setup nav visibility persist failed: {}", response.status());
    }
}

#[allow(clippy::too_many_lines)] // setup gate sequence mirrors Go handler order
async fn api_setup_post(req: HttpRequest, State(state): State, body: String) -> Response {
    let snapshot = match auth_snapshot(&state) {
        Ok(snapshot) => snapshot,
        Err(response) => return *response,
    };
    let fail = |status: u16, message: &str| {
        auth_json_response(
            status,
            json!({"success": false, "error": message}),
            None,
            None,
        )
    };
    if snapshot.state != auth::SetupState::Undecided {
        return fail(
            403,
            "Setup already completed or password path already chosen",
        );
    }
    if !request_is_local(&req) {
        return fail(403, "Setup is only available from the local machine");
    }
    if !loopback_guard_ok(&req) {
        return fail(403, "Cross-site setup is prohibited");
    }
    if body.len() > auth::MAX_AUTH_BODY {
        return fail(400, "invalid JSON");
    }
    let Ok(parsed) = serde_json::from_str::<Value>(&body) else {
        return fail(400, "invalid JSON");
    };
    let Some(object) = parsed.as_object() else {
        return fail(400, "invalid JSON");
    };
    let advanced = object
        .get("advancedMode")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let skip = object
        .get("skipPassword")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if skip {
        let winner = state.auth.lock().ok().and_then(|mut guard| {
            guard
                .as_mut()
                .and_then(|store| store.setup_decide(None, now_ms()).ok())
        });
        return match winner {
            Some(true) => {
                if !advanced {
                    apply_personal_nav(&state);
                }
                let cookie = issue_session_cookie(&state, &req);
                auth_json_response(
                    200,
                    json!({
                        "success": true,
                        "passwordSkipped": true,
                        "warning": auth::WARN_SETUP_SKIPPED,
                    }),
                    cookie,
                    None,
                )
            }
            Some(false) => fail(
                403,
                "Setup already completed or password path already chosen",
            ),
            None => fail(500, "Failed to record setup"),
        };
    }
    let password = object
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if let Err(message) = auth::validate_new_password(&password) {
        return fail(400, &message);
    }
    let Ok(_permit) = state.verify_semaphore.clone().try_acquire_owned() else {
        return auth_json_response(
            429,
            json!({
                "success": false,
                "error": "Too many authentication attempts. Try again in 1s.",
                "retryAfter": 1,
            }),
            None,
            Some(1),
        );
    };
    let hashed = tokio::task::spawn_blocking(move || auth::hash_password(&password)).await;
    let Ok(Ok(hash)) = hashed else {
        return fail(500, "Failed to hash password");
    };
    let winner = state.auth.lock().ok().and_then(|mut guard| {
        guard
            .as_mut()
            .and_then(|store| store.setup_decide(Some(&hash), now_ms()).ok())
    });
    match winner {
        Some(true) => {
            if !advanced {
                apply_personal_nav(&state);
            }
            let cookie = issue_session_cookie(&state, &req);
            auth_json_response(200, json!({"success": true}), cookie, None)
        }
        Some(false) => fail(
            403,
            "Setup already completed or password path already chosen",
        ),
        None => fail(500, "Failed to record setup"),
    }
}

#[allow(clippy::too_many_lines)] // login sequence mirrors Go handler order
async fn api_auth_login(req: HttpRequest, State(state): State, body: String) -> Response {
    if let Err(response) = auth_snapshot(&state) {
        return *response;
    }
    if body.len() > auth::MAX_AUTH_BODY {
        return auth_json_response(400, json!({"error": "invalid JSON"}), None, None);
    }
    let Ok(parsed) = serde_json::from_str::<Value>(&body) else {
        return auth_json_response(400, json!({"error": "invalid JSON"}), None, None);
    };
    let password = parsed
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let new_password = parsed
        .get("newPassword")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // totpCode is accepted and ignored: TOTP is a named
    // 501 gap and never required, so no code is checked.
    let stored_hash = state.auth.lock().ok().and_then(|guard| {
        guard
            .as_ref()
            .and_then(|store| store.password_hash().ok().flatten())
    });
    let Ok(_permit) = state.verify_semaphore.clone().try_acquire_owned() else {
        // Bounded verification: excess attempts answer 429
        // without verifying (stated divergence from a pure
        // correct-password-always-works rule under flood).
        return auth_json_response(
            429,
            // No resetHint here: the hint appears only
            // after the per-IP lockout threshold, never on
            // a flood 429 (no pre-threshold oracle).
            json!({
                "error": "Too many authentication attempts. Try again in 1s.",
                "retryAfter": 1,
            }),
            None,
            Some(1),
        );
    };
    let candidate = password.clone();
    let verified = tokio::task::spawn_blocking(move || {
        if let Some(hash) = &stored_hash {
            !candidate.is_empty()
                && candidate.len() <= auth::MAX_PASSWORD_LEN
                && auth::verify_password(&candidate, hash)
        } else {
            // No password set: dummy verify for timing, never
            // a match — there is no default password.
            auth::verify_dummy(&candidate);
            false
        }
    })
    .await
    .unwrap_or(false);
    let ip = peer_ip(&req).unwrap_or(std::net::IpAddr::from([127, 0, 0, 1]));
    if !verified {
        let outcome = state.login_backoff.lock().map_or(
            auth::FailOutcome {
                remaining: 0,
                retry_after: None,
            },
            |mut backoff| backoff.record_failure(ip, now_ms()),
        );
        return match outcome.retry_after {
            Some(retry) => auth_json_response(
                429,
                json!({
                    "error": format!(
                        "Too many failed attempts. Try again in {retry}s. {}",
                        auth::RESET_HINT
                    ),
                    "retryAfter": retry,
                    "resetHint": auth::RESET_HINT,
                }),
                None,
                Some(retry),
            ),
            None => auth_json_response(
                401,
                json!({
                    "error": format!(
                        "Invalid password. {} attempt(s) left before lockout.",
                        outcome.remaining
                    ),
                    "remainingBeforeLock": outcome.remaining,
                }),
                None,
                None,
            ),
        };
    }
    if let Ok(mut backoff) = state.login_backoff.lock() {
        backoff.record_success(ip);
    }
    // Optional rotation in the same call (Go login shape):
    // revokes every session, then issues the caller's.
    if !new_password.is_empty() {
        if let Err(message) = auth::validate_new_password(&new_password) {
            return auth_json_response(
                400,
                json!({"success": false, "error": message}),
                None,
                None,
            );
        }
        let hashed = tokio::task::spawn_blocking(move || auth::hash_password(&new_password)).await;
        let Ok(Ok(hash)) = hashed else {
            return auth_json_response(
                500,
                json!({"success": false, "error": "Failed to hash password"}),
                None,
                None,
            );
        };
        let applied = state.auth.lock().ok().and_then(|mut guard| {
            guard
                .as_mut()
                .map(|store| store.set_password(&hash, None, now_ms()))
        });
        if !matches!(applied, Some(Ok(()))) {
            return auth_json_response(
                500,
                json!({"success": false, "error": "Failed to change password"}),
                None,
                None,
            );
        }
    }
    let cookie = issue_session_cookie(&state, &req);
    auth_json_response(
        200,
        json!({"success": true, "mustChangePassword": false}),
        cookie,
        None,
    )
}

async fn api_auth_logout(req: HttpRequest, State(state): State) -> Response {
    if let Some(token) = session_token(&req)
        && let Ok(guard) = state.auth.lock()
        && let Some(store) = guard.as_ref()
    {
        store.delete_session(&token);
    }
    auth_json_response(
        200,
        json!({"success": true}),
        Some(auth::clear_cookie(cookie_secure_for(&req))),
        None,
    )
}

async fn api_lockouts(State(state): State) -> Response {
    let lockouts = state
        .login_backoff
        .lock()
        .map_or_else(|_| Vec::new(), |mut backoff| backoff.list(now_ms()));
    auth_json_response(200, json!({"lockouts": lockouts}), None, None)
}

async fn api_lockouts_unlock(State(state): State, body: String) -> Response {
    let Ok(parsed) = serde_json::from_str::<Value>(&body) else {
        return envelope_error_response(400, "invalid JSON");
    };
    if parsed.get("action").and_then(Value::as_str) != Some("unlock") {
        return envelope_error_response(400, "unknown action");
    }
    let ip = parsed
        .get("ip")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if ip.is_empty() {
        return envelope_error_response(400, "missing ip");
    }
    if let Ok(mut backoff) = state.login_backoff.lock() {
        backoff.unlock(&ip);
    }
    auth_json_response(200, json!({"unlocked": ip}), None, None)
}

async fn api_totp_get() -> Response {
    auth_json_response(
        200,
        json!({"enabled": false, "backupCodesRemaining": 0, "hasPendingSetup": false}),
        None,
        None,
    )
}

async fn api_totp_post() -> Response {
    auth_json_response(501, json!({"error": auth::TOTP_GAP}), None, None)
}

async fn providers(State(state): State) -> Json<Value> {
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

/// 9router-go `healthH`: `HealthBody` + CORS headers (the
/// dashboard tunnel/Tailscale cards probe cross-origin).
/// Draining 503 is a named gap: stop is SIGTERM with a 2s
/// shutdown timeout, there is no drain mark to read yet.
async fn health() -> Response {
    let mut response = HttpResponse::Ok();
    for (name, value) in health::CORS_HEADERS {
        response.insert_header((name, value));
    }
    response.json(health::health_body())
}

/// 9router-go `WriteCORSPreflight`: 204 + CORS headers.
async fn health_preflight() -> Response {
    let mut response = HttpResponse::NoContent();
    for (name, value) in health::CORS_HEADERS {
        response.insert_header((name, value));
    }
    response.finish()
}

// ---------- dashboard core /api reads (dashboard_api) ----------

/// Stored config re-read from disk for freshness (like
/// `dashboard_config`); the in-memory copy stands in when no
/// file exists yet.
fn fresh_stored(state: &AppState) -> router_core::config_store::StoredConfig {
    match std::fs::read(&state.config_file) {
        Ok(content) => {
            let mut stored = router_core::config_store::load_from_bytes(Some(&content)).0;
            if let Ok(vault) = state.vault.lock() {
                let _ =
                    router_core::config_store::apply_vault(&state.data_dir, &mut stored, &vault);
            }
            stored
        }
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

/// Parse the `userModelPricing` settings overlay (Go
/// `applyUserModelPricing` + `SetUserPricingOverrides`):
/// provider -> model -> {input, output, cached,
/// `cache_creation`} numeric rates. Malformed providers/models/
/// rows are dropped with a named warning and valid rows kept;
/// negative/non-finite rates drop the row (hardening over Go,
/// which accepts them).
fn pricing_overlay_from_raw(
    raw: &serde_json::Map<String, Value>,
) -> router_core::pricing::UserPricing {
    use router_core::pricing::ModelPricing;
    let Some(overlay) = raw.get("userModelPricing") else {
        return router_core::pricing::UserPricing::empty();
    };
    let Some(providers) = overlay.as_object() else {
        tracing::warn!("userModelPricing ignored: not an object");
        return router_core::pricing::UserPricing::empty();
    };
    let mut rows: Vec<(String, Vec<(String, ModelPricing)>)> = Vec::new();
    for (provider, models) in providers {
        let Some(models) = models.as_object() else {
            tracing::warn!(provider, "userModelPricing provider ignored: not an object");
            continue;
        };
        let mut row = Vec::new();
        for (model, fields) in models {
            let Some(fields) = fields.as_object() else {
                tracing::warn!(
                    provider,
                    model,
                    "userModelPricing row ignored: not an object"
                );
                continue;
            };
            let mut rates = ModelPricing::default();
            let mut any_set = false;
            let mut invalid = false;
            for (key, slot) in [
                ("input", &mut rates.input_per_1m),
                ("output", &mut rates.output_per_1m),
                ("cached", &mut rates.cached_per_1m),
                ("cache_creation", &mut rates.cache_creation_per_1m),
            ] {
                match fields.get(key) {
                    None => {}
                    Some(value) => match value.as_f64() {
                        Some(rate) if rate.is_finite() && rate >= 0.0 => {
                            *slot = rate;
                            any_set = true;
                        }
                        _ => {
                            tracing::warn!(
                                provider,
                                model,
                                key,
                                "userModelPricing rate ignored: not a non-negative number"
                            );
                            invalid = true;
                        }
                    },
                }
            }
            if invalid || !any_set || rates.is_zero() {
                if !invalid {
                    tracing::warn!(
                        provider,
                        model,
                        "userModelPricing row ignored: no usable rate"
                    );
                }
                continue;
            }
            row.push((model.clone(), rates));
        }
        if !row.is_empty() {
            rows.push((provider.clone(), row));
        }
    }
    router_core::pricing::UserPricing::from_rows(rows)
}

/// Clone of the live pricing overlay.
fn pricing_snapshot(state: &AppState) -> router_core::pricing::UserPricing {
    state.pricing.lock().map_or_else(
        |_| router_core::pricing::UserPricing::empty(),
        |g| g.clone(),
    )
}

/// Shared synced-catalog snapshot (`Arc` clone; the price
/// map itself is never copied per request).
fn synced_snapshot(state: &AppState) -> std::sync::Arc<router_core::pricing::SyncedPricing> {
    state.synced.lock().map_or_else(
        |_| router_core::pricing::SyncedPricing::empty_arc(),
        |g| g.pricing.clone(),
    )
}

/// Pricing seed for a served turn: canonical provider from
/// the lane source, served model id, live overlay + synced
/// snapshots. The same seed prices the Anthropic stamp and
/// the activity ledger, so both read one calculation.
fn pricing_seed(state: &AppState, source: &str, model: &str) -> router_core::pricing::PricingSeed {
    router_core::pricing::PricingSeed::new(
        source,
        model,
        pricing_snapshot(state),
        synced_snapshot(state),
    )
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

/// Settings view with the real auth overlay (1a-iii).
fn settings_view_now(state: &AppState) -> Value {
    let stored = fresh_stored(state);
    let snapshot = auth_snapshot(state).unwrap_or(auth::AuthSnapshot {
        state: auth::SetupState::Undecided,
        fresh: false,
        has_password: false,
    });
    let require_api_key = state.keys.lock().is_ok_and(|guard| {
        guard
            .as_ref()
            .is_some_and(|store| store.counts().is_ok_and(|(total, _)| total > 0))
    });
    dashboard_api::settings_view(
        &raw_config_map(&stored),
        &stored.plugins,
        &snapshot,
        require_api_key,
    )
}

async fn api_settings(State(state): State) -> Json<Value> {
    Json(settings_view_now(&state))
}

async fn api_connections(State(state): State) -> Json<Value> {
    let (zen_ids, kilo_ids) = lane_model_ids(&state);
    Json(dashboard_api::connections_view_state(
        &fresh_raw(&state),
        &zen_ids,
        &kilo_ids,
        now_ms(),
    ))
}

async fn api_providers_catalog() -> Json<Value> {
    Json(dashboard_api::catalog_view())
}

async fn api_providers_client(State(state): State, uri: Uri) -> Json<Value> {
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
    Json(dashboard_api::providers_client_view_state(
        &fresh_raw(&state),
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
async fn api_suggested_models(uri: Uri) -> Response {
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

async fn api_combos(State(state): State) -> Json<Value> {
    let stored = fresh_stored(&state);
    Json(dashboard_api::combos_view(
        &stored.combos,
        &raw_config_map(&stored),
    ))
}

async fn api_provider_nodes() -> Json<Value> {
    Json(json!({ "nodes": [] }))
}

fn run_keys(req: &HttpRequest, state: &AppState, op: &str, id: &str, body: &str) -> Response {
    // Keys guard (1a-i loopback guard, augmented 1a-iii —
    // the peer check is not silently dropped): loopback
    // peer + loopback Host + same-origin evidence, OR a
    // valid dashboard session with same-origin evidence
    // (the LAN dashboard case). A client key never counts.
    let header = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok());
    if let Err(outcome) = keys::guard(
        req.peer_addr().map(|a| a.ip()),
        header("host"),
        header("origin"),
        header("referer"),
        header("sec-fetch-site"),
    ) && !(has_valid_session(state, req) && csrf_ok_for(req))
    {
        return reply_response(
            outcome.status,
            Some("application/json"),
            outcome.body.to_string().into_bytes(),
        );
    }
    let mut outcome = match state.keys.lock() {
        Ok(mut guard) => match guard.as_mut() {
            Some(store) => keys::apply_op(
                store,
                op,
                id,
                body,
                &keys::rfc3339_utc(now_ms()),
                &keys::mint,
            ),
            None => keys::store_unavailable(state.keys_error.as_deref()),
        },
        Err(_) => keys::store_unavailable(Some("keys store lock poisoned")),
    };
    // Runtime bind-matrix warning: deleting/toggling away
    // the last active key while bound non-loopback means a
    // restart will refuse the bind.
    if !keys::is_loopback(state.bind_ip)
        && matches!(op, "delete" | "bulk_delete" | "toggle")
        && outcome.status == 200
    {
        let active = state.keys.lock().ok().and_then(|guard| {
            guard
                .as_ref()
                .and_then(|store| store.counts().ok().map(|(_, active)| active))
        });
        if active == Some(0) {
            let note =
                "restart will refuse the non-loopback bind until an active client key exists";
            match outcome.body.get("warning").and_then(Value::as_str) {
                Some(existing) => {
                    outcome.body["warning"] = json!(format!("{existing}; {note}"));
                }
                None => {
                    outcome.body["warning"] = json!(note);
                }
            }
            tracing::warn!(
                "last active client key gone on a non-loopback bind; restart will refuse"
            );
        }
    }
    reply_response(
        outcome.status,
        Some("application/json"),
        outcome.body.to_string().into_bytes(),
    )
}

async fn api_keys(req: HttpRequest, State(state): State) -> Response {
    run_keys(&req, &state, "list", "", "")
}

async fn api_keys_create(req: HttpRequest, State(state): State, body: String) -> Response {
    run_keys(&req, &state, "create", "", &body)
}

async fn api_keys_bulk_delete(req: HttpRequest, State(state): State, body: String) -> Response {
    run_keys(&req, &state, "bulk_delete", "", &body)
}

async fn api_keys_import(req: HttpRequest, State(state): State, body: String) -> Response {
    run_keys(&req, &state, "import", "", &body)
}

async fn api_keys_delete(
    req: HttpRequest,
    State(state): State,
    path: web::Path<String>,
) -> Response {
    run_keys(
        &req,
        &state,
        "delete",
        &dashboard_stub::unescape_segment(&path.into_inner()),
        "",
    )
}

async fn api_keys_update(
    req: HttpRequest,
    State(state): State,
    path: web::Path<String>,
    body: String,
) -> Response {
    run_keys(
        &req,
        &state,
        "update",
        &dashboard_stub::unescape_segment(&path.into_inner()),
        &body,
    )
}

async fn api_keys_toggle(
    req: HttpRequest,
    State(state): State,
    path: web::Path<String>,
    body: String,
) -> Response {
    run_keys(
        &req,
        &state,
        "toggle",
        &dashboard_stub::unescape_segment(&path.into_inner()),
        &body,
    )
}

async fn api_keys_rotate(
    req: HttpRequest,
    State(state): State,
    path: web::Path<String>,
) -> Response {
    run_keys(
        &req,
        &state,
        "rotate",
        &dashboard_stub::unescape_segment(&path.into_inner()),
        "",
    )
}

async fn api_keys_reset_quota(
    req: HttpRequest,
    State(state): State,
    path: web::Path<String>,
) -> Response {
    run_keys(
        &req,
        &state,
        "reset_quota",
        &dashboard_stub::unescape_segment(&path.into_inner()),
        "",
    )
}

async fn api_keys_models(
    req: HttpRequest,
    State(state): State,
    path: web::Path<String>,
) -> Response {
    run_keys(
        &req,
        &state,
        "models_get",
        &dashboard_stub::unescape_segment(&path.into_inner()),
        "",
    )
}

async fn api_keys_budget(
    req: HttpRequest,
    State(state): State,
    path: web::Path<String>,
) -> Response {
    run_keys(
        &req,
        &state,
        "budget",
        &dashboard_stub::unescape_segment(&path.into_inner()),
        "",
    )
}

async fn api_plans(req: HttpRequest, State(state): State) -> Response {
    run_keys(&req, &state, "plans", "", "")
}

async fn api_notifications(State(state): State, uri: Uri) -> Response {
    let unread_only = matches!(
        dashboard::query_get(uri.query(), "unread").as_str(),
        "1" | "true"
    );
    let body = dashboard_stub::notifications_view(&fresh_raw(&state), unread_only);
    reply_response(200, Some("application/json"), body.to_string().into_bytes())
}

async fn api_version() -> Json<Value> {
    Json(dashboard_api::version_view(
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        now_ms(),
    ))
}

// `/api/health` is the same 9router-go healthH as `/health`
// (registered above); no separate handler.

// ---------- dashboard writes (dashboard_writes) ----------

/// Persist the raw config map to `config.json` atomically
/// (tmp + rename, 0600 like the recorded atomic write) and
/// swap the live stored config so writes apply without a
/// restart. Returns Go's 500 shape on failure.
fn persist_raw(
    state: &AppState,
    raw: &serde_json::Map<String, Value>,
) -> Result<(), Box<Response>> {
    persist_raw_inner(state, raw, false)
}

/// Rotate persist: re-wrapped DEKs are legitimate.
fn persist_raw_rewrapped(
    state: &AppState,
    raw: &serde_json::Map<String, Value>,
) -> Result<(), Box<Response>> {
    persist_raw_inner(state, raw, true)
}

#[allow(clippy::too_many_lines)] // plugins/auth/vault/persist sequence
fn persist_raw_inner(
    state: &AppState,
    raw: &serde_json::Map<String, Value>,
    allow_rewrap: bool,
) -> Result<(), Box<Response>> {
    // C1 migrate-on-save: nested bansos `plugins` expands to
    // flat canonical keys (canonical wins), nested removed.
    let mut raw = raw.clone();
    if let Some(plugins) = raw.get("plugins").and_then(Value::as_object).cloned() {
        for (name, enabled_key, level_key) in [
            ("rtk", "rtkEnabled", "rtkIntensity"),
            ("caveman", "cavemanEnabled", "cavemanLevel"),
            ("ponytail", "ponytailEnabled", "ponytailLevel"),
            ("adhd", "adhdEnabled", "adhdLevel"),
            ("antislop", "antislopEnabled", "antislopLevel"),
        ] {
            if let Some(entry) = plugins.get(name).and_then(Value::as_object) {
                if !raw.contains_key(enabled_key)
                    && let Some(enabled) = entry.get("enabled")
                {
                    raw.insert(enabled_key.to_string(), enabled.clone());
                }
                if !raw.contains_key(level_key)
                    && let Some(level) = entry.get("level").and_then(Value::as_str)
                {
                    let level = if name == "rtk" {
                        match level {
                            "lite" => "minimal",
                            "ultra" => "aggressive",
                            _ => "standard",
                        }
                    } else {
                        level
                    };
                    raw.insert(level_key.to_string(), json!(level));
                }
            }
        }
        raw.remove("plugins");
    }
    // Legacy auth keys never persist (1a-iii): the auth
    // store owns requireLogin/password; tokenVersion is
    // Go's JWT epoch and means nothing here.
    for key in ["requireLogin", "password", "tokenVersion"] {
        raw.remove(key);
    }
    // 1b-0: unused webhook/tunnel/tailscale secrets never
    // persist (writes refuse by name in settings_write;
    // pre-existing values drop on the next save).
    for key in [
        "webhookSecret",
        "tunnelToken",
        "tunnelCfApiToken",
        "tailscaleAuthKey",
        // Secret-shaped plants / pre-existing values drop on
        // the next save (settings/export strip them sooner).
        "mitmSudoEncrypted",
        "cfApiToken",
        "apiKey",
        "apiKeys",
        "authToken",
        "accessToken",
        "refreshToken",
        "newPassword",
        "currentPassword",
    ] {
        raw.remove(key);
    }
    // Pre-existing blocked override headers (x-api-key…)
    // strip on persist, not just on read/export.
    dashboard_stub::strip_blocked_overrides(&mut raw);
    // Nested secret-shaped plants drop at rest too (the
    // legitimate credential slot localUpstreams is exempt;
    // kiloApiKey/sealed pair are handled by seal below).
    for (key, value) in &mut raw {
        if key != "localUpstreams" {
            *value = dashboard_api::sanitize_secret_value(value);
        }
    }
    // Upstream rows: credential fields stay, secret-shaped
    // extras (planted headers/tokens) drop.
    if let Some(rows) = raw.get_mut("localUpstreams").and_then(Value::as_array_mut) {
        for row in rows.iter_mut().filter_map(Value::as_object_mut) {
            row.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "name"
                        | "baseUrl"
                        | "apiKey"
                        | "apiKeyWrappedDek"
                        | "apiKeyCiphertext"
                        | "models"
                        | "enabled"
                        | "weight"
                        | "priority"
                ) || !dashboard_api::sanitize_secret_value(&json!({ key.clone(): 1 }))
                    .as_object()
                    .is_some_and(serde_json::Map::is_empty)
            });
            for (key, value) in &mut *row {
                if !matches!(
                    key.as_str(),
                    "apiKey" | "apiKeyWrappedDek" | "apiKeyCiphertext"
                ) {
                    *value = dashboard_api::sanitize_secret_value(value);
                }
            }
        }
    }
    // Vault (1b): seal plaintext credential slots, blank
    // preserves stored, sealed never overwritten without a
    // working master, malformed master refuses new plaintext.
    {
        let existing = raw_config_map(&fresh_stored(state));
        let vault = state
            .vault
            .lock()
            .map_or_else(|_| router_core::vault::Vault::disabled(), |g| g.clone());
        let seal_result = if allow_rewrap {
            router_core::config_store::seal_raw_secrets_rewrapped(&mut raw, &existing, &vault)
        } else {
            router_core::config_store::seal_raw_secrets(&mut raw, &existing, &vault)
        };
        if let Err(message) = seal_result {
            return Err(Box::new(envelope_error_response(500, &message)));
        }
    }
    let overlay = pricing_overlay_from_raw(&raw);
    let body = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(raw)).unwrap_or_else(|_| "{}".to_string())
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
        return Err(Box::new(reply_response(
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
        )));
    }
    let (mut stored, _) = router_core::config_store::load_from_bytes(Some(body.as_bytes()));
    if let Ok(vault) = state.vault.lock() {
        let _ = router_core::config_store::apply_vault(&state.data_dir, &mut stored, &vault);
    }
    if let Ok(mut guard) = state.stored.lock() {
        *guard = stored;
    }
    if let Ok(mut guard) = state.pricing.lock() {
        *guard = overlay;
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
        return *response;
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

/// SSO config fields whose non-empty values are a named
/// 501 gap (empty values are a no-op the profile form
/// sends routinely).
const SSO_CONFIG_FIELDS: [&str; 5] = [
    "oidcIssuerUrl",
    "oidcClientId",
    "oidcClientSecret",
    "samlEntryPoint",
    "samlCert",
];

#[allow(clippy::too_many_lines)] // auth intercept + settings merge sequence
async fn api_settings_write(req: HttpRequest, State(state): State, body: String) -> Response {
    let previous_logo = fresh_raw(&state)
        .get("appLogoUrl")
        .and_then(Value::as_str)
        .map(str::to_string);
    let clears_logo = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|value| {
            value
                .get("appLogoUrl")
                .and_then(Value::as_str)
                .map(str::is_empty)
        })
        .unwrap_or(false);
    // 1a-iii intercept: auth fields are pulled out before
    // the raw-map core runs; they never land in config.json.
    let mut updates = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|value| value.as_object().cloned());
    let (mut require_login, mut new_password, mut current_password) = (None, None, None);
    let mut sso_gap = false;
    if let Some(map) = updates.as_mut() {
        if let Some(value) = map.remove("requireLogin") {
            require_login = Some(value);
        }
        if let Some(value) = map.remove("newPassword") {
            new_password = Some(value);
        }
        if let Some(value) = map.remove("currentPassword") {
            current_password = Some(value);
        }
        // Derived overlays are not writable.
        map.remove("requireApiKey");
        map.remove("hasPassword");
        if let Some(mode) = map.get("authMode").and_then(Value::as_str)
            && mode != "password"
        {
            sso_gap = true;
        }
        if let Some(sso_type) = map.get("ssoType").and_then(Value::as_str)
            && !matches!(sso_type, "" | "oidc")
        {
            sso_gap = true;
        }
        for field in SSO_CONFIG_FIELDS {
            match map.get(field).and_then(Value::as_str) {
                Some(value) if !value.trim().is_empty() => sso_gap = true,
                Some(_) => {
                    map.remove(field);
                }
                None => {}
            }
        }
    }
    let sanitized_body = updates.as_ref().map_or_else(
        || body.clone(),
        |map| Value::Object(map.clone()).to_string(),
    );
    let outcome = dashboard_writes::settings_write(&fresh_raw(&state), &sanitized_body);
    if outcome.status != 200 {
        // Protected keys / sessionTimeout / validation all
        // refuse before any auth state changes (Go order).
        return run_write(&state, outcome);
    }
    if sso_gap {
        return envelope_error_response(501, auth::SSO_GAP);
    }
    let require_value: Option<bool> = match &require_login {
        None => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return envelope_error_response(400, "requireLogin must be a boolean"),
    };
    let new_password_text: Option<String> = match &new_password {
        None => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return envelope_error_response(400, "newPassword is required"),
    };
    if let Some(text) = &new_password_text
        && let Err(message) = auth::validate_new_password(text)
    {
        return envelope_error_response(400, &message);
    }
    let mut cookie: Option<String> = None;
    let mut warning: Option<&str> = None;
    if require_value.is_some() || new_password_text.is_some() {
        let snapshot = match auth_snapshot(&state) {
            Ok(snapshot) => snapshot,
            Err(response) => return *response,
        };
        // While login is off/undecided there is no session
        // to authorize an auth change: loopback guard only.
        // (Login on: the gate already demanded a session.)
        if !snapshot.gate_requires_session() && !loopback_guard_ok(&req) {
            return envelope_error_response(
                403,
                "dashboard auth changes are loopback-only while login is off",
            );
        }
        if require_value == Some(false)
            && snapshot.state == auth::SetupState::On
            && !keys::is_loopback(state.bind_ip)
        {
            return envelope_error_response(
                409,
                &format!(
                    "refusing to turn requireLogin off while bound to non-loopback {}; \
                     restart on loopback first",
                    state.bind_ip
                ),
            );
        }
        if require_value == Some(true) && new_password_text.is_none() && !snapshot.has_password {
            return envelope_error_response(400, "set a dashboard password before requiring login");
        }
        if let Some(text) = &new_password_text {
            let current = current_password
                .as_ref()
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let stored_hash = state.auth.lock().ok().and_then(|guard| {
                guard
                    .as_ref()
                    .and_then(|store| store.password_hash().ok().flatten())
            });
            let Ok(_permit) = state.verify_semaphore.clone().try_acquire_owned() else {
                return auth_json_response(
                    429,
                    json!({"error": {"message": "too many authentication attempts", "type": "rate_limit_error", "code": "rate_limit_exceeded"}, "retryAfter": 1}),
                    None,
                    Some(1),
                );
            };
            let new_text = text.clone();
            let checked = tokio::task::spawn_blocking(move || {
                let current_ok = match &stored_hash {
                    Some(hash) => {
                        !current.is_empty()
                            && current.len() <= auth::MAX_PASSWORD_LEN
                            && auth::verify_password(&current, hash)
                    }
                    // First set: empty current only — there
                    // is no default password to type.
                    None => current.is_empty(),
                };
                if current_ok {
                    auth::hash_password(&new_text).map(Some)
                } else {
                    Ok(None)
                }
            })
            .await;
            let hash = match checked {
                Ok(Ok(Some(hash))) => hash,
                Ok(Ok(None)) => {
                    return envelope_error_response(401, "Invalid current password");
                }
                _ => return envelope_error_response(500, "Failed to hash password"),
            };
            let applied = state.auth.lock().ok().and_then(|mut guard| {
                guard
                    .as_mut()
                    .map(|store| store.set_password(&hash, require_value, now_ms()))
            });
            if !matches!(applied, Some(Ok(()))) {
                return envelope_error_response(500, "Failed to change password");
            }
            if require_value == Some(false) {
                warning = Some(auth::WARN_REQUIRE_LOGIN_OFF);
                cookie = Some(auth::clear_cookie(cookie_secure_for(&req)));
            } else {
                // Revoked every session; re-issue the caller.
                cookie = issue_session_cookie(&state, &req);
            }
        } else if let Some(value) = require_value {
            let already = matches!(
                (snapshot.state, value),
                (auth::SetupState::On, true) | (auth::SetupState::Off, false)
            );
            if !already {
                let applied = state.auth.lock().ok().and_then(|mut guard| {
                    guard
                        .as_mut()
                        .map(|store| store.set_require_login(value, now_ms()))
                });
                if !matches!(applied, Some(Ok(()))) {
                    return envelope_error_response(500, "Failed to update requireLogin");
                }
                if value {
                    cookie = issue_session_cookie(&state, &req);
                } else {
                    warning = Some(auth::WARN_REQUIRE_LOGIN_OFF);
                    cookie = Some(auth::clear_cookie(cookie_secure_for(&req)));
                }
            } else if !value {
                warning = Some(auth::WARN_REQUIRE_LOGIN_OFF);
            }
        }
    }
    if clears_logo
        && let Some(previous) = previous_logo
        && let Some(name) = previous.strip_prefix("/uploads/")
        && name.starts_with("logo.")
    {
        let _ = std::fs::remove_file(state.data_dir.join("uploads").join(name));
    }
    // Go answers the full sanitized settings (GET shape).
    if let Some(raw) = &outcome.raw
        && let Err(response) = persist_raw(&state, raw)
    {
        return *response;
    }
    let mut view = settings_view_now(&state);
    if let Some(warning) = warning {
        view["warning"] = json!(warning);
    }
    auth_json_response(200, view, cookie, None)
}

async fn api_combo_create(State(state): State, body: String) -> Response {
    run_write(
        &state,
        dashboard_writes::combo_create(&fresh_raw(&state), &body),
    )
}

async fn api_combo_update(State(state): State, path: web::Path<String>, body: String) -> Response {
    let id = path.into_inner();
    run_write(
        &state,
        dashboard_writes::combo_update(&fresh_raw(&state), &id, &body),
    )
}

async fn api_combo_delete(State(state): State, path: web::Path<String>) -> Response {
    let id = path.into_inner();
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

async fn api_combo_preview(State(state): State, path: web::Path<String>, body: String) -> Response {
    let id = path.into_inner();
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

async fn api_combo_load(State(state): State, path: web::Path<String>, body: String) -> Response {
    let id = path.into_inner();
    run_write(
        &state,
        dashboard_writes::combo_smart(&fresh_raw(&state), &id, &body, &candidate_ids(&state), true),
    )
}

async fn api_combo_reconcile(State(state): State, uri: Uri) -> Response {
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

/// `POST /api/tokensaver/caveman/test` (T1a): dashboard-gated
/// like every `/api/*` route (session once login is on, CSRF
/// on mutation); the sample text is answered, never logged.
async fn api_caveman_test(body: String) -> Response {
    let (status, value) = tokensaver::caveman_test(&body);
    reply_response(
        status,
        Some("application/json"),
        value.to_string().into_bytes(),
    )
}

/// `POST /api/tokensaver/rtk/test` (T1b): dashboard-gated
/// like caveman/test (session once login is on, CSRF on
/// mutation, client key never grants); the payload rides
/// the route table cap (2MiB + 256KiB) via the `String`
/// extractor and the sample is answered, never logged or
/// persisted.
async fn api_rtk_test(State(state): State, body: String) -> Response {
    let stored = stored_snapshot(&state);
    let raw = raw_config_map(&stored);
    let (status, value) = rtk::rtk_test(&body, &raw, &stored.plugins.rtk.level);
    reply_response(
        status,
        Some("application/json"),
        value.to_string().into_bytes(),
    )
}

/// `GET /api/tokensaver/rtk/filters` (T1b): the filter
/// catalog with stored categories/filters applied,
/// dashboard-gated like `rtk/test`.
async fn api_rtk_filters(State(state): State) -> Response {
    let stored = stored_snapshot(&state);
    let raw = raw_config_map(&stored);
    let (status, value) = rtk::rtk_filters(&raw, &stored.plugins.rtk.level);
    reply_response(
        status,
        Some("application/json"),
        value.to_string().into_bytes(),
    )
}

/// Guardrails dashboard routes: one core
/// over the store; a store that failed to open answers an
/// honest 500 instead of bricking the server.
fn guardrails_reply(
    state: &AppState,
    method: &str,
    path: &str,
    id: Option<&str>,
    query: Option<&str>,
    body: &str,
) -> Response {
    let outcome = state.guardrails.lock().map_or_else(
        |_| {
            (
                500,
                json!({"error": {"message": "guardrails store lock poisoned",
                        "type": "server_error", "code": "internal_server_error"}}),
            )
        },
        |guard| match guard.as_ref() {
            Some(store) => guardrails::dashboard_op(store, method, path, id, query, body, now_ms()),
            None => (
                500,
                json!({"error": {"message": format!(
                            "guardrails store unavailable: {}",
                            state.guardrails_error.as_deref().unwrap_or("unknown error")),
                        "type": "server_error", "code": "internal_server_error"}}),
            ),
        },
    );
    reply_response(
        outcome.0,
        Some("application/json"),
        outcome.1.to_string().into_bytes(),
    )
}

async fn api_guardrails(req: HttpRequest, State(state): State, uri: Uri, body: String) -> Response {
    guardrails_reply(
        &state,
        req.method().as_str(),
        req.path(),
        None,
        uri.query(),
        &body,
    )
}

async fn api_guardrails_id(
    req: HttpRequest,
    State(state): State,
    uri: Uri,
    path: web::Path<String>,
    body: String,
) -> Response {
    guardrails_reply(
        &state,
        req.method().as_str(),
        "/api/guardrails/policies",
        Some(&path),
        uri.query(),
        &body,
    )
}

/// Inbound guardrails enforcement (fail-open): resolve
/// global + apikey policy and return the verdict. Disabled
/// switch, missing store, or a poisoned lock forward the
/// original body unscanned (server-log audit only, no
/// matched text). Callers apply `Masked`/`Block` before
/// parse/provider/activity, so blocked requests write no
/// activity row — only the guardrail audit row.
fn guardrails_inbound(
    state: &AppState,
    identity: Option<&keys::AuthIdentity>,
    body: &str,
) -> guardrails::Verdict {
    let raw = fresh_raw(state);
    if !guardrails::guardrails_enabled(&raw) {
        return guardrails::Verdict::Pass;
    }
    let Ok(guard) = state.guardrails.lock() else {
        tracing::warn!("guardrails store lock poisoned; forwarding unscanned (fail-open)");
        return guardrails::Verdict::Pass;
    };
    let Some(store) = guard.as_ref() else {
        tracing::warn!("guardrails store unavailable; forwarding unscanned (fail-open)");
        return guardrails::Verdict::Pass;
    };
    guardrails::inbound_scan(
        store,
        &raw,
        identity.map_or("", |identity| identity.id.as_str()),
        body,
        now_ms(),
    )
}

/// Go block response: 400 `OpenAI` envelope, identical on
/// chat/messages/responses/playground. Names no detector
/// and carries no matched text.
fn guardrails_block_response() -> Response {
    reply_response(
        400,
        Some("application/json"),
        guardrails::BLOCK_BODY.as_bytes().to_vec(),
    )
}

/// Apply a verdict to a lane body: `Ok(body)` to forward
/// (original byte-identical on `Pass`/`warn`/`log_only`, masked
/// rewrite on Masked), `Err(response)` on Block.
fn guardrails_apply(
    state: &AppState,
    identity: Option<&keys::AuthIdentity>,
    body: String,
) -> Result<String, Box<Response>> {
    match guardrails_inbound(state, identity, &body) {
        guardrails::Verdict::Pass => Ok(body),
        guardrails::Verdict::Masked(masked) => Ok(masked),
        guardrails::Verdict::Block => Err(Box::new(guardrails_block_response())),
    }
}

/// Outbound guardrails enforcement (fail-open): resolve
/// global -> model -> apikey on the requested model and
/// scan the buffered non-streaming response once. Disabled
/// switch, missing store, or a poisoned lock forward the
/// response unscanned (server-log audit only). Streaming
/// responses never reach here.
fn guardrails_outbound(
    state: &AppState,
    identity: Option<&keys::AuthIdentity>,
    requested_model: &str,
    body: &str,
) -> guardrails::Verdict {
    let raw = fresh_raw(state);
    if !guardrails::guardrails_enabled(&raw) {
        return guardrails::Verdict::Pass;
    }
    let Ok(guard) = state.guardrails.lock() else {
        tracing::warn!("guardrails store lock poisoned; forwarding response unscanned (fail-open)");
        return guardrails::Verdict::Pass;
    };
    let Some(store) = guard.as_ref() else {
        tracing::warn!("guardrails store unavailable; forwarding response unscanned (fail-open)");
        return guardrails::Verdict::Pass;
    };
    guardrails::outbound_scan(
        store,
        &raw,
        identity.map_or("", |identity| identity.id.as_str()),
        requested_model,
        body,
        now_ms(),
    )
}

fn guardrails_enabled_now(state: &AppState) -> bool {
    guardrails::guardrails_enabled(&fresh_raw(state))
}

/// Go outbound block response: 451 envelope, identical on
/// chat/messages/responses/playground. Names no detector
/// and carries no matched text.
fn guardrails_outbound_block_response() -> Response {
    reply_response(
        451,
        Some("application/json"),
        guardrails::OUTBOUND_BLOCK_BODY.as_bytes().to_vec(),
    )
}

/// Playground: validate + rebuild, then forward through the
/// same chat machinery (combo/failover/activity included);
/// the reply is the chat lane's verbatim, SSE when streamed.
async fn api_playground_chat(
    State(state): State,
    caller_headers: CallerHeaders,
    body: String,
) -> Response {
    let chat = match dashboard_writes::playground_body(&body) {
        Ok(chat) => chat,
        Err(outcome) => return run_write(&state, outcome),
    };
    let text = chat.to_string();
    // Playground shares the inbound guardrails path (global
    // policy; no client-key identity on this surface).
    let text = match guardrails_apply(&state, None, text) {
        Ok(text) => text,
        Err(response) => return *response,
    };
    let Some(parsed) = parse_request_body(&text) else {
        return error_response(400, "", "invalid request body", 0);
    };
    let started = std::time::Instant::now();
    // Dashboard playground: not a client-key surface (1a-iii
    // session governs it); attribution is the local bucket.
    match forward_chat(
        &state,
        &caller_headers,
        &parsed,
        "playground",
        started,
        None,
    )
    .await
    {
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
        Err(e) if e.guardrail_blocked => guardrails_outbound_block_response(),
        Err(e) => error_response(e.status, &e.typ, &e.message, e.retry_after_ms),
    }
}

/// System restart: validate like Go, answer, then re-exec
/// this binary with its original arguments after a short
/// delay so the response flushes first. The listener fd is
/// close-on-exec, so the new image rebinds the same port.
async fn api_system_restart(headers: CallerHeaders, body: String) -> Response {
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

async fn api_models_custom_write(State(state): State, body: String) -> Response {
    run_write(
        &state,
        dashboard_writes::custom_model_write(&fresh_raw(&state), &body),
    )
}

async fn api_models_custom_delete(State(state): State, path: web::Path<String>) -> Response {
    let key = path.into_inner();
    run_write(
        &state,
        dashboard_writes::custom_model_delete(&fresh_raw(&state), &key),
    )
}

async fn api_provider_models_delete(State(state): State, path: web::Path<String>) -> Response {
    let provider = path.into_inner();
    run_write(
        &state,
        dashboard_writes::provider_models_delete(&fresh_raw(&state), &provider),
    )
}

async fn api_models_disabled_write(
    State(state): State,
    path: web::Path<String>,
    body: String,
) -> Response {
    let provider = path.into_inner();
    run_write(
        &state,
        dashboard_writes::disabled_write(&fresh_raw(&state), &provider, &body),
    )
}

async fn api_models_auto_disable(State(state): State, body: String) -> Response {
    run_write(
        &state,
        dashboard_writes::auto_disable_write(&fresh_raw(&state), &body),
    )
}

async fn api_models_health_write(State(state): State, body: String) -> Response {
    run_write(
        &state,
        dashboard_writes::health_write(&fresh_raw(&state), &body),
    )
}

async fn api_models_alias_write(State(state): State, body: String) -> Response {
    run_write(
        &state,
        dashboard_writes::alias_write(&fresh_raw(&state), &body),
    )
}

async fn api_models_alias_delete(State(state): State, uri: Uri) -> Response {
    let alias = query_opt(uri.query(), "alias");
    run_write(
        &state,
        dashboard_writes::alias_delete(&fresh_raw(&state), alias.as_deref()),
    )
}

async fn api_cache_delete(uri: Uri) -> Response {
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

async fn api_cache_entry_delete(uri: Uri) -> Response {
    let id = query_opt(uri.query(), "id");
    let signature = query_opt(uri.query(), "signature");
    let outcome = dashboard_writes::cache_entry_delete(id.as_deref(), signature.as_deref());
    reply_response(
        outcome.status,
        Some("application/json"),
        outcome.body.to_string().into_bytes(),
    )
}

async fn api_breakers_reset_all(State(state): State) -> Response {
    if let Ok(mut cooldowns) = state.cooldowns.lock() {
        cooldowns.clear_all();
    }
    Json(json!({ "status": "ok" })).into_response()
}

async fn api_breaker_reset(State(state): State, path: web::Path<(String, String)>) -> Response {
    let (provider, model) = path.into_inner();
    let outcome = dashboard_writes::breaker_reset(&provider, &model);
    if outcome.status == 200
        && let Ok(mut cooldowns) = state.cooldowns.lock()
    {
        // Cooldowns key by canonical provider/model (F1).
        cooldowns.clear(&format!("{provider}/{model}"));
    }
    reply_response(
        outcome.status,
        Some("application/json"),
        outcome.body.to_string().into_bytes(),
    )
}

async fn api_console_level_write(State(state): State, body: String) -> Response {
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

async fn api_console_clear(State(state): State) -> Response {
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

// ---------- stub sweep (dashboard_stub) ----------

fn gap_response(message: &str) -> Response {
    run_write_no_state(dashboard_stub::gap(message))
}

#[allow(clippy::needless_pass_by_value)] // outcome consumed by caller convention
fn run_write_no_state(outcome: dashboard_writes::WriteOutcome) -> Response {
    reply_response(
        outcome.status,
        Some("application/json"),
        outcome.body.to_string().into_bytes(),
    )
}

async fn api_gap_custom() -> Response {
    gap_response(dashboard_stub::CUSTOM_GAP)
}

async fn api_gap_proxy() -> Response {
    gap_response(dashboard_stub::PROXY_GAP)
}

fn pool_test_job_slot() -> &'static Mutex<Value> {
    static SLOT: std::sync::OnceLock<Mutex<Value>> = std::sync::OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(json!({ "running": false, "total": 0, "completed": 0, "passed": 0, "failed": 0, "results": [] })))
}

async fn api_proxy_pool_create(State(state): State, body: String) -> Response {
    run_write(
        &state,
        proxy::proxy_pool_create(&fresh_raw(&state), &body, now_ms()),
    )
}

async fn api_proxy_pool_update(
    State(state): State,
    path: web::Path<String>,
    body: String,
) -> Response {
    let id = dashboard_stub::unescape_segment(&path.into_inner());
    run_write(
        &state,
        proxy::proxy_pool_update(&fresh_raw(&state), &id, &body, now_ms()),
    )
}

async fn api_proxy_pool_delete(State(state): State, path: web::Path<String>) -> Response {
    let id = dashboard_stub::unescape_segment(&path.into_inner());
    run_write(
        &state,
        proxy::proxy_pool_delete(&fresh_raw(&state), &id, now_ms()),
    )
}

async fn api_proxy_pool_test(State(state): State, path: web::Path<String>) -> Response {
    let id = dashboard_stub::unescape_segment(&path.into_inner());
    let raw = fresh_raw(&state);
    if !proxy::list_pools(&raw)
        .iter()
        .any(|p| p.get("id").and_then(Value::as_str) == Some(id.as_str()))
    {
        return envelope_error_response(404, "proxy pool not found");
    }
    let (body, next_raw) = {
        let mut local_rt = proxy::ProxyRuntime::default();
        proxy::test_pool_by_id(&raw, &mut local_rt, &id, now_ms()).await
    };
    if let Some(next_raw) = next_raw
        && let Err(response) = persist_raw(&state, &next_raw)
    {
        return *response;
    }
    reply_response(200, Some("application/json"), body.to_string().into_bytes())
}

async fn run_test_all_job(state: std::sync::Arc<AppState>) {
    let ids: Vec<String> = proxy::list_pools(&fresh_raw(&state))
        .iter()
        .map(|p| {
            p.get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        })
        .collect();
    if let Ok(mut slot) = pool_test_job_slot().lock() {
        *slot = json!({
            "running": !ids.is_empty(),
            "total": ids.len(),
            "completed": 0,
            "passed": 0,
            "failed": 0,
            "results": [],
            "startedAt": dashboard_api::format_rfc3339(now_ms()),
        });
    }
    let mut completed = 0usize;
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut results: Vec<Value> = Vec::new();
    for chunk in ids.chunks(4) {
        let mut joinset = tokio::task::JoinSet::new();
        for id in chunk.iter().cloned() {
            let st = state.clone();
            joinset.spawn(async move {
                let raw = fresh_raw(&st);
                let mut local_rt = proxy::ProxyRuntime::default();
                let (body, next_raw) =
                    proxy::test_pool_by_id(&raw, &mut local_rt, &id, now_ms()).await;
                if let Some(nr) = next_raw {
                    let _ = persist_raw(&st, &nr);
                }
                (id, body)
            });
        }
        while let Some(Ok((id, body))) = joinset.join_next().await {
            completed += 1;
            if body
                .get("success")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                passed += 1;
            } else {
                failed += 1;
            }
            results.push(json!({ "id": id, "success": body["success"], "latency": body["latency"], "error": body.get("error").cloned().unwrap_or(Value::Null) }));
        }
    }
    if let Ok(mut slot) = pool_test_job_slot().lock() {
        *slot = json!({
            "running": false,
            "total": ids.len(),
            "completed": completed,
            "passed": passed,
            "failed": failed,
            "results": results,
            "startedAt": slot.get("startedAt").cloned().unwrap_or(Value::Null),
            "finishedAt": dashboard_api::format_rfc3339(now_ms()),
        });
    }
}

async fn api_proxy_pool_test_all(State(state): State) -> Response {
    let running = pool_test_job_slot()
        .lock()
        .ok()
        .and_then(|s| s.get("running").and_then(Value::as_bool))
        .unwrap_or(false);
    if running {
        return reply_response(
            409,
            Some("application/json"),
            json!({ "error": "Proxy pool health check already running" })
                .to_string()
                .into_bytes(),
        );
    }
    let snapshot = pool_test_job_slot()
        .lock()
        .ok()
        .map_or_else(|| json!({}), |s| s.clone());
    tokio::spawn(run_test_all_job(std::sync::Arc::clone(&state)));
    reply_response(
        202,
        Some("application/json"),
        snapshot.to_string().into_bytes(),
    )
}

async fn api_proxy_pool_test_all_status() -> Response {
    let snapshot = pool_test_job_slot()
        .lock()
        .ok()
        .map_or_else(|| json!({}), |s| s.clone());
    reply_response(
        200,
        Some("application/json"),
        snapshot.to_string().into_bytes(),
    )
}

async fn api_settings_proxy_test(body: String) -> Response {
    let (proxy_url, test_url, timeout_ms) = match proxy::proxy_test_request(&body) {
        Ok(params) => params,
        Err(outcome) => return run_write_no_state(outcome),
    };
    let (status, body) = proxy::run_proxy_test(&proxy_url, &test_url, timeout_ms).await;
    reply_response(
        status,
        Some("application/json"),
        body.to_string().into_bytes(),
    )
}

/// `GET /api/vault/status` (Go HandleGetVaultStatus):
/// enabled + sealed/plaintext credential-slot counts.
/// Dashboard-gated by the table-wide gate like every /api.
async fn api_vault_status(State(state): State) -> Response {
    let raw = fresh_raw(&state);
    let (sealed, plaintext) = router_core::config_store::vault_counts(&raw);
    let enabled = state.vault.lock().is_ok_and(|vault| vault.enabled());
    Json(json!({
        "enabled": enabled,
        "sealedCount": sealed,
        "plaintextCount": plaintext,
    }))
    .into_response()
}

/// `POST /api/vault/rotate` (Go HandleRotateVault): re-wrap
/// every DEK under the supplied new master key; failures
/// named and left byte-identical. The new key is never
/// logged or persisted — operator updates the env.
async fn api_vault_rotate(State(state): State, body: String) -> Response {
    let mut vault = match state.vault.lock() {
        Ok(guard) => guard.clone(),
        Err(_) => return envelope_error_response(500, "vault state unavailable"),
    };
    if !vault.enabled() {
        return envelope_error_response(
            400,
            "Credential vault is disabled. Set ROUTER_MASTER_KEY before rotating.",
        );
    }
    let master_key = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|value| {
            value
                .get("masterKey")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    let new_key = match router_core::vault::decode_master_key(&master_key) {
        Ok(key) => key,
        Err(error) => return envelope_error_response(400, &error.to_string()),
    };
    let mut raw = fresh_raw(&state);
    let (rewrapped, failures) =
        router_core::config_store::rewrap_raw_secrets(&mut raw, &vault, &new_key);
    if let Err(response) = persist_raw_rewrapped(&state, &raw) {
        return *response;
    }
    if vault.rotate(new_key).is_err() {
        return envelope_error_response(500, "vault: rotate failed");
    }
    if let Ok(mut guard) = state.vault.lock() {
        *guard = vault;
    }
    Json(json!({
        "status": "ok",
        "rewrapped": rewrapped,
        "failures": failures,
    }))
    .into_response()
}

async fn api_gap_tunnel() -> Response {
    gap_response(dashboard_stub::TUNNEL_GAP)
}

async fn api_gap_version() -> Response {
    gap_response(dashboard_stub::VERSION_GAP)
}

async fn api_connection_update(
    State(state): State,
    path: web::Path<String>,
    body: String,
) -> Response {
    let id = dashboard_stub::unescape_segment(&path.into_inner());
    run_write(
        &state,
        proxy::connection_update_with_pools(&fresh_raw(&state), &id, &body),
    )
}

async fn api_connection_reorder(
    State(state): State,
    path: web::Path<String>,
    body: String,
) -> Response {
    let id = dashboard_stub::unescape_segment(&path.into_inner());
    let outcome = dashboard_stub::connection_reorder(&fresh_raw(&state), &id, &body);
    if outcome.status != 200 {
        return run_write(&state, outcome);
    }
    // Go answers sanitized connection rows in the new order.
    let raw = outcome.raw.clone().unwrap_or_else(|| fresh_raw(&state));
    if let Err(response) = persist_raw(&state, &raw) {
        return *response;
    }
    let (zen_ids, kilo_ids) = lane_model_ids(&state);
    let connections = dashboard_api::connections_view_state(&raw, &zen_ids, &kilo_ids, now_ms());
    Json(json!({
        "status": "ok",
        "id": id,
        "connections": connections,
    }))
    .into_response()
}

async fn api_provider_validate(body: String) -> Response {
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let provider = parsed
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if provider.is_empty() {
        return run_write_no_state(dashboard_writes::error(
            400,
            "Provider and API key required",
        ));
    }
    // Go/UI shape for an unsupported provider: a clear
    // named-gap refusal, never a fake valid.
    Json(json!({
        "valid": false,
        "supported": false,
        "error": dashboard_stub::CUSTOM_GAP,
    }))
    .into_response()
}

async fn api_provider_models(State(state): State, path: web::Path<String>) -> Response {
    let id = dashboard_stub::unescape_segment(&path.into_inner());
    let canonical = dashboard_stub::canonical_provider(&id);
    let source = match canonical.as_str() {
        "opencode" => "zen",
        "kilocode" => "kilo",
        _ => return gap_response(dashboard_stub::CUSTOM_GAP),
    };
    let models: Vec<Value> = catalog_snapshot(&state)
        .iter()
        .filter(|model| model.source == source)
        .map(|model| json!({ "id": model.id }))
        .collect();
    Json(json!({
        "provider": canonical,
        "connectionId": id,
        "models": models,
    }))
    .into_response()
}

/// Probe one model through the chat machinery with a tiny
/// prompt; Go's `{ok, latencyMs, status?, error?}` verdict.
async fn probe_model(state: &std::sync::Arc<AppState>, model: &str) -> Value {
    let started = std::time::Instant::now();
    let target = dashboard_stub::strip_lane_prefix(model);
    let parsed = router_translator::value::Value::parse(
        &json!({
            "model": target,
            "messages": [{ "role": "user", "content": "hi" }],
            "max_tokens": 1024,
            "stream": false,
        })
        .to_string(),
    )
    .unwrap_or(router_translator::value::Value::Null);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(45),
        forward_chat(
            state,
            &CallerHeaders(HeaderMap::new()),
            &parsed,
            "probe",
            started,
            None,
        ),
    )
    .await;
    let latency = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    match result {
        Ok(Ok(reply)) => {
            // The probe verdict reads the reply a chat client
            // would see (Go dispatchProbe -> HandleChatCompletions):
            // Zen forces upstream SSE even for stream:false, so
            // the raw body is an event stream, not completion
            // JSON. Fold/translate first, then judge.
            let request = parsed.clone();
            let (status, _content_type, body) =
                tokio::task::spawn_blocking(move || transform_chat_reply(reply, &request))
                    .await
                    .unwrap_or_else(|_| {
                        (
                            502,
                            Some("application/json".to_string()),
                            br#"{"error":{"message":"translation failed"}}"#.to_vec(),
                        )
                    });
            probe_verdict(status, &body, latency)
        }
        Ok(Err(err)) => json!({
            "ok": false,
            "latencyMs": latency,
            "status": err.status,
            "error": format!("HTTP {}: {}", err.status, err.message),
        }),
        Err(_) => json!({
            "ok": false,
            "latencyMs": latency,
            "error": "probe timed out",
        }),
    }
}

/// Go `chatVerdict` over the folded chat reply: an error
/// envelope under HTTP 200, a provider-reported non-success
/// status, then no completion at all. A length-limited
/// reasoning-only reply is a pass with a note.
#[allow(clippy::too_many_lines)] // verdict sequence mirrors Go chatVerdict order
fn probe_verdict(status: u16, body: &[u8], latency: i64) -> Value {
    let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let error_message = match parsed.get("error") {
        Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
        Some(error) => error
            .get("message")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
            .map(str::to_string),
        None => None,
    };
    if status != 200 {
        let detail = error_message
            .or_else(|| {
                ["msg", "message", "detail"]
                    .iter()
                    .find_map(|key| parsed.get(key).and_then(Value::as_str))
                    .filter(|m| !m.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let error = if detail.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("HTTP {status}: {detail}")
        };
        return json!({
            "ok": false,
            "latencyMs": latency,
            "status": status,
            "error": error,
        });
    }
    if let Some(message) = error_message {
        return json!({
            "ok": false,
            "latencyMs": latency,
            "status": status,
            "error": message,
        });
    }
    if let Some(provider_status) = parsed.get("status").and_then(Value::as_str)
        && !matches!(provider_status, "" | "200" | "0")
        && let Some(text) = ["msg", "message"]
            .iter()
            .find_map(|key| parsed.get(key).and_then(Value::as_str))
            .filter(|m| !m.is_empty())
    {
        return json!({
            "ok": false,
            "latencyMs": latency,
            "status": status,
            "error": format!("Provider status {provider_status}: {text}"),
        });
    }
    let choice = parsed
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first());
    let Some(choice) = choice else {
        return json!({
            "ok": false,
            "latencyMs": latency,
            "status": status,
            "error": "Provider returned no completion choices for this model",
        });
    };
    let message = choice.get("message");
    let content = message
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let reasoning = [
        "reasoning",
        "reasoning_content",
        "thinking",
        "thinking_content",
    ]
    .iter()
    .find_map(|key| {
        message
            .and_then(|m| m.get(key))
            .and_then(Value::as_str)
            .filter(|r| !r.is_empty())
    });
    let has_tool_calls = message
        .and_then(|m| m.get("tool_calls"))
        .and_then(Value::as_array)
        .is_some_and(|calls| !calls.is_empty());
    if choice.get("finish_reason").and_then(Value::as_str) == Some("length")
        && reasoning.is_some()
        && content.trim().is_empty()
        && !has_tool_calls
    {
        return json!({
            "ok": true,
            "latencyMs": latency,
            "status": status,
            "note": "reasoning-only response (length-limited)",
        });
    }
    json!({ "ok": true, "latencyMs": latency, "status": status })
}

async fn api_connection_test(State(state): State, path: web::Path<String>) -> Response {
    let id = dashboard_stub::unescape_segment(&path.into_inner());
    let canonical = dashboard_stub::canonical_provider(&id);
    let source = match canonical.as_str() {
        "opencode" => "zen",
        "kilocode" => "kilo",
        _ => {
            return reply_response(
                404,
                Some("application/json"),
                json!({ "valid": false, "error": "Connection not found" })
                    .to_string()
                    .into_bytes(),
            );
        }
    };
    let catalog = fetch_catalog(&state).await;
    let Some(model) = catalog.iter().find(|model| model.source == source) else {
        return Json(json!({
            "valid": false,
            "error": "no models available on this lane to probe",
            "refreshed": false,
        }))
        .into_response();
    };
    let verdict = probe_model(&state, &model.id).await;
    let valid = verdict["ok"].as_bool().unwrap_or(false);
    let error = verdict["error"].as_str().map(str::to_string);
    let raw = dashboard_stub::connection_probe_record(
        &fresh_raw(&state),
        &canonical,
        valid,
        error.as_deref().unwrap_or(""),
        now_ms(),
    );
    let _ = persist_raw(&state, &raw);
    Json(json!({
        "valid": valid,
        "error": error,
        "refreshed": false,
    }))
    .into_response()
}

async fn api_model_test(State(state): State, body: String) -> Response {
    match dashboard_stub::model_test_validate(&body) {
        Ok(model) => Json(probe_model(&state, &model).await).into_response(),
        Err(outcome) => run_write_no_state(outcome),
    }
}

async fn api_combo_test_models(
    State(state): State,
    path: web::Path<String>,
    body: String,
) -> Response {
    let id = dashboard_stub::unescape_segment(&path.into_inner());
    let models = match dashboard_stub::combo_test_models(&fresh_raw(&state), &id, &body) {
        Ok(models) => models,
        Err(outcome) => return run_write_no_state(outcome),
    };
    let mut results = Vec::new();
    let mut alive = 0;
    for model in &models {
        let verdict = probe_model(&state, model).await;
        let ok = verdict["ok"].as_bool().unwrap_or(false);
        if ok {
            alive += 1;
        }
        let mut row = json!({
            "model": model,
            "ok": ok,
            "latencyMs": verdict["latencyMs"],
        });
        if let Some(status) = verdict.get("status") {
            row["status"] = status.clone();
        }
        if let Some(error) = verdict.get("error") {
            row["error"] = error.clone();
        }
        results.push(row);
    }
    Json(json!({
        "comboId": id,
        "summary": {
            "total": models.len(),
            "alive": alive,
            "dead": models.len() - alive,
        },
        "results": results,
    }))
    .into_response()
}

async fn api_node_availability(body: String) -> Response {
    run_write_no_state(dashboard_stub::node_availability(&body))
}

async fn api_node_validate(body: String) -> Response {
    let (base_url, api_key) = match dashboard_stub::node_validate(&body) {
        dashboard_stub::NodeValidate::Done(outcome) => return run_write_no_state(outcome),
        dashboard_stub::NodeValidate::Probe { base_url, api_key } => (base_url, api_key),
    };
    // DNS-rebinding guard: every resolved address must be
    // public. (TOCTOU between resolve and dial remains; the
    // static guard plus this check is the documented bound.)
    if let Some(host) = dashboard_stub::http_url_host(&base_url)
        && host.parse::<std::net::IpAddr>().is_err()
    {
        match tokio::net::lookup_host((host.as_str(), 443)).await {
            Ok(addresses) => {
                for address in addresses {
                    if dashboard_stub::is_private_host(&address.ip().to_string()) {
                        return Json(json!({
                            "valid": false,
                            "error": "URL not allowed",
                            "method": "models",
                        }))
                        .into_response();
                    }
                }
            }
            Err(_) => {
                return Json(json!({
                    "valid": false,
                    "error": "DNS lookup failed - check the URL",
                    "method": "models",
                }))
                .into_response();
            }
        }
    }
    let node_type = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|value| {
            value
                .get("type")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    let mut headers = std::collections::HashMap::new();
    if node_type == "anthropic-compatible" {
        headers.insert("x-api-key".to_string(), api_key);
        headers.insert("anthropic-version".to_string(), "2023-06-01".to_string());
    } else {
        headers.insert("authorization".to_string(), format!("Bearer {api_key}"));
    }
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let client = match wreq::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            return Json(json!({
                "valid": false,
                "error": err.to_string(),
                "method": "models",
            }))
            .into_response();
        }
    };
    let mut request = client.get(&url);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    match request.send().await {
        Ok(response) => Json(dashboard_stub::node_validate_verdict(
            response.status().as_u16(),
        ))
        .into_response(),
        Err(err) => {
            let text = err.to_string().to_ascii_lowercase();
            let message = if text.contains("timed out") || text.contains("timeout") {
                "Request timeout - provider node not responding"
            } else if text.contains("connect") {
                "Connection refused - provider node offline or unreachable"
            } else {
                "Request failed"
            };
            Json(json!({
                "valid": false,
                "error": message,
                "method": "models",
            }))
            .into_response()
        }
    }
}

async fn api_overrides_get(State(state): State, path: web::Path<String>) -> Response {
    let id = dashboard_stub::unescape_segment(&path.into_inner());
    run_write_no_state(dashboard_stub::overrides_get(&fresh_raw(&state), &id))
}

async fn api_overrides_put(State(state): State, path: web::Path<String>, body: String) -> Response {
    let id = dashboard_stub::unescape_segment(&path.into_inner());
    run_write(
        &state,
        dashboard_stub::overrides_put(&fresh_raw(&state), &id, &body),
    )
}

fn detected_caps_for(state: &AppState, provider: &str, model: &str) -> Value {
    let canonical = dashboard_stub::canonical_provider(provider);
    let source = match canonical.as_str() {
        "opencode" => Some("zen"),
        "kilocode" => Some("kilo"),
        _ => None,
    };
    let catalog = catalog_snapshot(state);
    let found = source.and_then(|source| {
        catalog
            .iter()
            .find(|entry| entry.source == source && entry.id == model)
            .or_else(|| {
                catalog.iter().find(|entry| {
                    entry.source == source && entry.id.ends_with(&format!("/{model}"))
                })
            })
    });
    dashboard_stub::detected_caps(found)
}

async fn api_caps_get(State(state): State, path: web::Path<(String, String)>) -> Response {
    let (provider, model) = path.into_inner();
    let provider = dashboard_stub::unescape_segment(&provider);
    let model = dashboard_stub::unescape_segment(&model);
    let detected = detected_caps_for(&state, &provider, &model);
    run_write_no_state(dashboard_stub::caps_get(
        &fresh_raw(&state),
        &provider,
        &model,
        detected,
    ))
}

async fn api_caps_put(
    State(state): State,
    path: web::Path<(String, String)>,
    body: String,
) -> Response {
    let (provider, model) = path.into_inner();
    let provider = dashboard_stub::unescape_segment(&provider);
    let model = dashboard_stub::unescape_segment(&model);
    let detected = detected_caps_for(&state, &provider, &model);
    run_write(
        &state,
        dashboard_stub::caps_put(&fresh_raw(&state), &provider, &model, &body, detected),
    )
}

async fn api_notifications_post(State(state): State, body: String) -> Response {
    run_write(
        &state,
        dashboard_stub::notifications_action(&fresh_raw(&state), &body, now_ms()),
    )
}

async fn api_proxy_pools(State(state): State) -> Json<Value> {
    Json(proxy::proxy_pools_view(&fresh_raw(&state)))
}

async fn api_jailbreak_catalog(State(state): State) -> Json<Value> {
    let mut ids: Vec<String> = catalog_snapshot(&state)
        .iter()
        .map(|model| model.id.clone())
        .collect();
    for combo in &fresh_stored(&state).combos {
        ids.push(format!("combo/{}", combo.name));
    }
    Json(dashboard_stub::jailbreak_catalog_view(ids))
}

async fn api_tunnel_status() -> Json<Value> {
    Json(dashboard_stub::tunnel_status_view())
}

async fn api_tailscale_check() -> Json<Value> {
    Json(dashboard_stub::tailscale_check_view(std::env::consts::OS))
}

/// Force-refresh the named lanes, bypassing the warm cache
/// and swapping only those lanes. Single-flight-ish: waits
/// for an in-flight catalog refresh to settle first.
/// Returns `(refreshed lanes, failed lanes, last error,
/// revived deprecations)`.
async fn refresh_lanes(
    state: &std::sync::Arc<AppState>,
    lanes: &[&str],
) -> (Vec<String>, Vec<String>, String, usize) {
    for _ in 0..300 {
        if !state
            .catalog_refreshing
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let mut refreshed = Vec::new();
    let mut failed = Vec::new();
    let mut last_error = String::new();
    let mut revived = 0;
    let mut catalog = catalog_snapshot(state);
    let mut raw = fresh_raw(state);
    for lane in lanes {
        let source = if *lane == "opencode" { "zen" } else { "kilo" };
        let fetched = if *lane == "opencode" {
            fetch_catalog_live(state).await
        } else {
            fetch_kilo_catalog_live(state).await
        };
        match fetched {
            Some(models) if !models.is_empty() => {
                let ids: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
                let (next, count) = dashboard_stub::clear_live_deprecations(&raw, lane, &ids);
                if let Some(next) = next {
                    raw = next;
                    revived += count;
                }
                catalog.retain(|model| model.source != source);
                catalog.extend(models);
                refreshed.push((*lane).to_string());
            }
            _ => {
                failed.push((*lane).to_string());
                last_error = format!("{lane} catalog fetch failed");
            }
        }
    }
    if !refreshed.is_empty() {
        if let Ok(mut cache) = state.catalog.lock() {
            *cache = Some(catalog);
        }
        state
            .catalog_ready
            .store(true, std::sync::atomic::Ordering::SeqCst);
        state
            .catalog_fetched_ms
            .store(now_ms(), std::sync::atomic::Ordering::SeqCst);
        if revived > 0 {
            let _ = persist_raw(state, &raw);
        }
    }
    if let Ok(mut sync) = state.catalog_sync.lock() {
        *sync = (
            Some(dashboard_api::format_rfc3339(now_ms())),
            last_error.clone(),
        );
    }
    state
        .catalog_refreshing
        .store(false, std::sync::atomic::Ordering::SeqCst);
    (refreshed, failed, last_error, revived)
}

fn catalog_state_view(state: &AppState) -> Value {
    let (last_sync, last_error) = state
        .catalog_sync
        .lock()
        .map_or((None, String::new()), |guard| guard.clone());
    let mut view = json!({
        "running": state
            .catalog_refreshing
            .load(std::sync::atomic::Ordering::SeqCst),
        "modelCount": catalog_snapshot(state).len(),
    });
    if let Some(stamp) = last_sync {
        view["lastSync"] = json!(stamp);
    }
    if !last_error.is_empty() {
        view["lastError"] = json!(last_error);
    }
    view
}

async fn api_models_sync(State(state): State, uri: Uri) -> Response {
    let provider = dashboard::query_get(uri.query(), "provider");
    let Some(lanes) = dashboard_stub::sync_lanes(&provider) else {
        return run_write_no_state(dashboard_writes::error(
            404,
            "no active connections to sync",
        ));
    };
    let raw = fresh_raw(&state);
    let active: Vec<&str> = lanes
        .into_iter()
        .filter(|lane| dashboard_stub::connection_flags(&raw, lane).0)
        .collect();
    if active.is_empty() {
        return run_write_no_state(dashboard_writes::error(
            404,
            "no active connections to sync",
        ));
    }
    let (refreshed, failed, last_error, revived) = refresh_lanes(&state, &active).await;
    if refreshed.is_empty() && !failed.is_empty() {
        return run_write_no_state(dashboard_writes::error(
            502,
            &format!("model sync failed: {last_error}"),
        ));
    }
    Json(json!({
        "success": true,
        "provider": provider,
        "synced": refreshed.len(),
        "failed": failed.len(),
        "skipped": 0,
        "revived": revived,
        "lastError": last_error,
        "catalogState": catalog_state_view(&state),
    }))
    .into_response()
}

async fn api_live_catalog_refresh(State(state): State, uri: Uri) -> Response {
    let provider = dashboard::query_get(uri.query(), "provider");
    let Some(lanes) = dashboard_stub::sync_lanes(&provider) else {
        return run_write_no_state(dashboard_writes::error(
            404,
            &format!("unknown provider: {provider}"),
        ));
    };
    let (refreshed, failed, _last_error, _revived) = refresh_lanes(&state, &lanes).await;
    if refreshed.is_empty() && !failed.is_empty() {
        return run_write_no_state(dashboard_writes::error(502, "live catalog refresh failed"));
    }
    Json(json!({
        "success": true,
        "refreshed": refreshed.len(),
        "failed": failed.len(),
        "skipped": 0,
    }))
    .into_response()
}

async fn api_version_check(State(state): State) -> Json<Value> {
    let now = now_ms();
    if let Ok(cache) = state.version_cache.lock()
        && let Some((stamp, view)) = cache.as_ref()
        && now - stamp < 3_600_000
    {
        return Json(view.clone());
    }
    // Allowlisted outbound check: this repo's GitHub latest
    // release only. Any failure is hasUpdate:false + note,
    // never a faked update.
    let current = env!("CARGO_PKG_VERSION");
    let fetched = async {
        let client = wreq::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .ok()?;
        let response = client
            .get("https://api.github.com/repos/jamesandrs/9router-rs/releases/latest")
            .header("user-agent", "9router-rs")
            .header("accept", "application/vnd.github+json")
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let body = response.text().await.ok()?;
        let parsed: Value = serde_json::from_str(&body).ok()?;
        let tag = parsed.get("tag_name")?.as_str()?.to_string();
        let url = parsed
            .get("html_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Some((tag, url))
    }
    .await;
    let view = match fetched {
        Some((tag, url)) => dashboard_stub::version_check_view(
            current,
            Some(&tag),
            &url,
            "",
            std::env::consts::OS,
            std::env::consts::ARCH,
            now,
        ),
        None => dashboard_stub::version_check_view(
            current,
            None,
            "",
            "update check unavailable (no release feed answered); self-update is not supported",
            std::env::consts::OS,
            std::env::consts::ARCH,
            now,
        ),
    };
    if let Ok(mut cache) = state.version_cache.lock() {
        *cache = Some((now, view.clone()));
    }
    Json(view)
}

async fn api_changelog() -> Response {
    reply_response(
        200,
        Some("text/markdown; charset=utf-8"),
        include_str!("../../../CHANGELOG.md").as_bytes().to_vec(),
    )
}

fn dir_size_bytes(path: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                dir_size_bytes(&path)
            } else {
                entry.metadata().map_or(0, |meta| meta.len())
            }
        })
        .sum()
}

fn database_sizes(state: &AppState) -> (u64, usize, Option<i64>, Option<i64>, u64) {
    let config = std::fs::metadata(&state.config_file).map_or(0, |meta| meta.len());
    let activity = dir_size_bytes(&state.data_dir.join("activity"));
    let (count, oldest, newest, reclaimable) =
        state.activity.lock().map_or((0, None, None, 0), |store| {
            let (count, oldest, newest) = store.inventory();
            (count, oldest, newest, store.db_report().reclaimable_bytes)
        });
    (config + activity, count, oldest, newest, reclaimable)
}

async fn api_database_stats(State(state): State) -> Json<Value> {
    let (size, count, oldest, newest, reclaimable) = database_sizes(&state);
    let mut view = json!({
        "databaseSizeBytes": size,
        "reclaimableBytes": reclaimable,
        "requestDetailsCount": count,
        "usageHistoryCount": count,
    });
    if let Some(stamp) = oldest {
        view["usageHistoryOldestTimestamp"] = json!(dashboard_api::format_rfc3339(stamp));
    }
    if let Some(stamp) = newest {
        view["usageHistoryNewestTimestamp"] = json!(dashboard_api::format_rfc3339(stamp));
    }
    Json(view)
}

async fn api_database_prune(State(state): State, uri: Uri) -> Response {
    let raw = fresh_raw(&state);
    let days = raw
        .get("retentionDays")
        .and_then(Value::as_i64)
        .filter(|days| *days > 0)
        .unwrap_or(7);
    let dry_run = matches!(
        dashboard::query_get(uri.query(), "dryRun").as_str(),
        "1" | "true" | "yes"
    );
    let cutoff = now_ms() - days * 86_400_000;
    // A1: a failed DB delete (e.g. locked) aborts before
    // JSONL and reports success:false — never pruned counts
    // for rows that would resurrect from the unpruned DB.
    let outcome = state
        .activity
        .lock()
        .map_or(Ok((0, 0)), |mut store| store.prune_before(cutoff, dry_run));
    let (pruned, _carried) = outcome.clone().unwrap_or((0, 0));
    let mut view = json!({
        "success": outcome.is_ok(),
        "pruned": pruned,
        "byAge": pruned,
        "bySize": 0,
    });
    if let Err(error) = &outcome {
        view["error"] = json!(error);
    }
    if dry_run {
        view["dryRun"] = json!(true);
    }
    Json(view).into_response()
}

#[allow(clippy::too_many_lines)] // Go validation ladder
async fn api_database_prune_usage(State(state): State, uri: Uri, body: String) -> Response {
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let dry_run = matches!(
        dashboard::query_get(uri.query(), "dryRun").as_str(),
        "1" | "true" | "yes"
    );
    let days_query = dashboard::query_get(uri.query(), "days");
    let before_query = dashboard::query_get(uri.query(), "before");
    let days = if days_query.is_empty() {
        parsed.get("days").and_then(Value::as_i64)
    } else {
        match days_query.parse::<i64>() {
            Ok(days) if days > 0 => Some(days),
            _ => {
                return run_write_no_state(dashboard_writes::flat_error(
                    400,
                    "days must be a positive integer",
                    "invalid_request",
                ));
            }
        }
    };
    if let Some(days) = days
        && days > 36_525
    {
        return run_write_no_state(dashboard_writes::flat_error(
            400,
            "days exceeds the 100-year ceiling",
            "invalid_request",
        ));
    }
    let before = if before_query.is_empty() {
        parsed
            .get("before")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    } else {
        before_query
    };
    let now = now_ms();
    let cutoff = if !before.is_empty() {
        let parsed_before = dashboard_api::parse_rfc3339_ms(&before)
            .or_else(|| dashboard_api::parse_rfc3339_ms(&format!("{before}T00:00:00Z")));
        match parsed_before {
            Some(stamp) if stamp < now => stamp,
            Some(_) => {
                return run_write_no_state(dashboard_writes::flat_error(
                    400,
                    "before must be an instant in the past",
                    "invalid_request",
                ));
            }
            None => {
                return run_write_no_state(dashboard_writes::flat_error(
                    400,
                    "before must be an RFC3339 timestamp or YYYY-MM-DD date",
                    "invalid_request",
                ));
            }
        }
    } else if let Some(days) = days.filter(|days| *days > 0) {
        now - days * 86_400_000
    } else {
        let setting = fresh_raw(&state)
            .get("usageHistoryRetentionDays")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if setting <= 0 {
            return run_write_no_state(dashboard_writes::flat_error(
                400,
                "give?days (or {\"days\":N}) greater than zero: to keep the ledger forever, set retention to Off instead of pruning",
                "invalid_request",
            ));
        }
        now - setting * 86_400_000
    };
    let outcome = state
        .activity
        .lock()
        .map_or(Ok((0, 0)), |mut store| store.prune_before(cutoff, dry_run));
    let (pruned, carried) = outcome.clone().unwrap_or((0, 0));
    let cutoff_text = dashboard_api::format_rfc3339(cutoff);
    if dry_run {
        Json(json!({
            "success": outcome.is_ok(),
            "dryRun": true,
            "wouldDelete": pruned,
            "cutoff": cutoff_text,
        }))
        .into_response()
    } else {
        let mut view = json!({
            "success": outcome.is_ok(),
            "dryRun": false,
            "pruned": pruned,
            "carriedTokens": carried,
            "cutoff": cutoff_text,
        });
        if let Err(error) = &outcome {
            view["error"] = json!(error);
        }
        Json(view).into_response()
    }
}

async fn api_database_vacuum(State(state): State) -> Json<Value> {
    // A1: real VACUUM on the activity SQLite store (Go
    // database_maintenance.go parity), then fresh sizes.
    let vacuum_ok = state
        .activity
        .lock()
        .map_or(true, |mut store| store.vacuum_db().2);
    let (size, _count, _oldest, _newest, reclaimable) = database_sizes(&state);
    Json(json!({
        "success": vacuum_ok,
        "databaseSizeBytes": size,
        "reclaimableBytes": reclaimable,
    }))
}

/// `x-9r-password` re-verification for database
/// export/import when the caller has no session and a
/// password is set (Go export step-up; import too, a
/// stated hardening). `None` = authorized.
async fn database_password_check(req: &HttpRequest, state: &AppState) -> Option<Response> {
    if has_valid_session(state, req) {
        return None;
    }
    let stored_hash = state.auth.lock().ok().and_then(|guard| {
        guard
            .as_ref()
            .and_then(|store| store.password_hash().ok().flatten())
    })?;
    let presented = header_str(req, "x-9r-password").unwrap_or("").to_string();
    let Ok(_permit) = state.verify_semaphore.clone().try_acquire_owned() else {
        return Some(auth_json_response(
            429,
            json!({"error": {"message": "too many authentication attempts", "type": "rate_limit_error", "code": "rate_limit_exceeded"}, "retryAfter": 1}),
            None,
            Some(1),
        ));
    };
    let verified = tokio::task::spawn_blocking(move || {
        !presented.is_empty()
            && presented.len() <= auth::MAX_PASSWORD_LEN
            && auth::verify_password(&presented, &stored_hash)
    })
    .await
    .unwrap_or(false);
    if verified {
        None
    } else {
        Some(envelope_error_response(
            401,
            "Unauthorized: dashboard password required",
        ))
    }
}

async fn api_database_export(req: HttpRequest, State(state): State) -> Response {
    if let Some(response) = database_password_check(&req, &state).await {
        return response;
    }
    let exported = dashboard_stub::database_export(&fresh_raw(&state));
    let date = dashboard_api::format_rfc3339(now_ms());
    let filename = format!("9router-backup-{}.json", &date[..10.min(date.len())]);
    let mut response = reply_response(
        200,
        Some("application/json"),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&exported).unwrap_or_else(|_| "{}".to_string())
        )
        .into_bytes(),
    );
    if let Ok(value) = actix_web::http::header::HeaderValue::from_str(&format!(
        "attachment; filename=\"{filename}\""
    )) {
        response
            .headers_mut()
            .insert(actix_web::http::header::CONTENT_DISPOSITION, value);
    }
    response
}

async fn api_database_import(
    req: HttpRequest,
    State(state): State,
    uri: Uri,
    body: web::Bytes,
) -> Response {
    if let Some(response) = database_password_check(&req, &state).await {
        return response;
    }
    let dry_run = matches!(
        dashboard::query_get(uri.query(), "dryRun").as_str(),
        "1" | "true" | "yes"
    );
    let text = String::from_utf8_lossy(&body);
    run_write(
        &state,
        dashboard_stub::database_import(&fresh_raw(&state), &text, dry_run),
    )
}

async fn api_currency_refresh(State(state): State, body: String) -> Response {
    let (code, codes, show_both) = match dashboard_stub::currency_refresh_validate(&body) {
        Ok(validated) => validated,
        Err(outcome) => return run_write_no_state(outcome),
    };
    let client = match wreq::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            return run_write_no_state(dashboard_writes::flat_error(
                502,
                &format!("no rate provider answered ({err})"),
                "upstream_error",
            ));
        }
    };
    let mut attempts = Vec::new();
    for source in dashboard_stub::CURRENCY_SOURCES {
        let fetched = async {
            let response = client
                .get(source)
                .header("user-agent", "9Router")
                .header("accept", "application/json")
                .send()
                .await
                .map_err(|err| err.to_string())?;
            if !response.status().is_success() {
                return Err(format!("HTTP {}", response.status().as_u16()));
            }
            let text = response.text().await.map_err(|err| err.to_string())?;
            if text.len() > 1024 * 1024 {
                return Err("response too large".to_string());
            }
            let parsed: Value = serde_json::from_str(&text).map_err(|err| err.to_string())?;
            let rates = parsed
                .get("rates")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            Ok::<serde_json::Map<String, Value>, String>(rates)
        }
        .await;
        match fetched {
            Ok(rates) if codes.iter().any(|wanted| rates.contains_key(wanted)) => {
                return run_write(
                    &state,
                    dashboard_stub::currency_refresh_apply(
                        &fresh_raw(&state),
                        &code,
                        &codes,
                        show_both,
                        &rates,
                        source,
                        now_ms(),
                    ),
                );
            }
            Ok(_) => attempts.push(format!("{source}: no requested rates")),
            Err(err) => attempts.push(format!("{source}: {err}")),
        }
    }
    run_write_no_state(dashboard_writes::flat_error(
        502,
        &format!("no rate provider answered ({})", attempts.join("; ")),
        "upstream_error",
    ))
}

async fn api_logo_upload(
    State(state): State,
    headers: CallerHeaders,
    body: web::Bytes,
) -> Response {
    let content_type = headers
        .0
        .get(actix_web::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let upload = match dashboard_stub::parse_logo_multipart(content_type, &body) {
        Ok(upload) => upload,
        Err(outcome) => return run_write_no_state(outcome),
    };
    let uploads = state.data_dir.join("uploads");
    let target = uploads.join(format!("logo{}", upload.ext));
    let write = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(&uploads)?;
        let tmp = uploads.join("logo.tmp");
        std::fs::write(&tmp, &upload.bytes)?;
        std::fs::rename(&tmp, &target)?;
        for (ext, _media) in dashboard_stub::LOGO_EXTENSIONS {
            if ext != upload.ext {
                let _ = std::fs::remove_file(uploads.join(format!("logo{ext}")));
            }
        }
        Ok(())
    })();
    if let Err(err) = write {
        return run_write_no_state(dashboard_writes::error(500, &err.to_string()));
    }
    let app_logo_url = format!("/uploads/logo{}", upload.ext);
    let mut raw = fresh_raw(&state);
    raw.insert("appLogoUrl".to_string(), json!(app_logo_url));
    if let Err(response) = persist_raw(&state, &raw) {
        return *response;
    }
    Json(json!({
        "status": "ok",
        "appLogoUrl": app_logo_url,
        "mediaType": dashboard_stub::logo_media_type(&upload.ext),
        "bytes": upload.bytes.len(),
    }))
    .into_response()
}

async fn api_logo_serve(State(state): State, path: web::Path<String>) -> Response {
    let name = dashboard_stub::unescape_segment(&path.into_inner());
    let found = dashboard_stub::LOGO_EXTENSIONS
        .iter()
        .find(|(ext, _media)| name == format!("logo{ext}"));
    let Some((ext, media)) = found else {
        return run_write_no_state(dashboard_writes::error(404, "not found"));
    };
    let Ok(bytes) = std::fs::read(state.data_dir.join("uploads").join(&name)) else {
        return run_write_no_state(dashboard_writes::error(404, "not found"));
    };
    let mut response = reply_response(200, Some(media), bytes);
    let headers = response.headers_mut();
    headers.insert(
        actix_web::http::header::CACHE_CONTROL,
        actix_web::http::header::HeaderValue::from_static("public, max-age=0, must-revalidate"),
    );
    headers.insert(
        actix_web::http::header::X_CONTENT_TYPE_OPTIONS,
        actix_web::http::header::HeaderValue::from_static("nosniff"),
    );
    if *ext == ".svg" {
        headers.insert(
            actix_web::http::header::CONTENT_SECURITY_POLICY,
            actix_web::http::header::HeaderValue::from_static(
                "default-src 'none'; style-src 'unsafe-inline'; sandbox",
            ),
        );
    }
    response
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

async fn api_usage_stats(State(state): State, uri: Uri) -> Json<Value> {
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

async fn api_usage_chart(State(state): State, uri: Uri) -> Json<Value> {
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

async fn api_usage_dashboard(State(state): State) -> Json<Value> {
    let now = now_ms();
    let (events, _) = activity_snapshot(&state, now);
    Json(dashboard_usage::usage_dashboard_view(
        &events,
        now,
        &activity::Tz::local(),
    ))
}

async fn api_usage_api_keys(State(state): State, uri: Uri) -> Json<Value> {
    let period = dashboard::query_get(uri.query(), "period");
    let (events, _) = activity_snapshot(&state, now_ms());
    let live = state
        .keys
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(keys::KeyStore::live_labels))
        .unwrap_or_default();
    Json(dashboard_usage::usage_api_keys_view(
        &events,
        &live,
        &period,
        now_ms(),
        &activity::Tz::local(),
    ))
}

async fn api_request_details(State(state): State, uri: Uri) -> Json<Value> {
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

async fn api_request_detail(State(state): State, path: web::Path<String>) -> Response {
    let id = path.into_inner();
    let (events, _) = activity_snapshot(&state, now_ms());
    let (status, view) = dashboard_usage::request_detail_view(&events, &id);
    reply_response(
        status,
        Some("application/json"),
        view.to_string().into_bytes(),
    )
}

async fn api_connection_usage(path: web::Path<String>) -> Response {
    let connection_id = path.into_inner();
    let (status, view) = dashboard_usage::connection_usage_view(&connection_id);
    reply_response(
        status,
        Some("application/json"),
        view.to_string().into_bytes(),
    )
}

async fn api_cache(uri: Uri) -> Json<Value> {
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

async fn api_cache_entries(uri: Uri) -> Json<Value> {
    let page = query_opt(uri.query(), "page");
    let limit = query_opt(uri.query(), "limit");
    Json(dashboard_usage::cache_entries_view(
        page.as_deref(),
        limit.as_deref(),
    ))
}

async fn api_compression(State(state): State, uri: Uri) -> Json<Value> {
    let period = query_opt(uri.query(), "period");
    let since = query_opt(uri.query(), "since");
    let (events, _) = activity_snapshot(&state, now_ms());
    Json(dashboard_usage::compression_analytics_view(
        &events,
        period.as_deref(),
        since.as_deref(),
        now_ms(),
        &activity::Tz::local(),
    ))
}

/// Minimal SSE body stream over an mpsc channel (no extra
/// stream combinator dependency beyond futures-core traits).
struct SseStream {
    rx: tokio::sync::mpsc::Receiver<Result<web::Bytes, std::convert::Infallible>>,
}

impl futures_core::Stream for SseStream {
    type Item = Result<web::Bytes, std::convert::Infallible>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

fn sse_response(
    rx: tokio::sync::mpsc::Receiver<Result<web::Bytes, std::convert::Infallible>>,
) -> Response {
    HttpResponse::Ok()
        .content_type("text/event-stream")
        .insert_header((header::CACHE_CONTROL, "no-cache, no-transform"))
        .insert_header((header::CONNECTION, "keep-alive"))
        .insert_header(("x-accel-buffering", "no"))
        .streaming(SseStream { rx })
}

async fn api_usage_stream(State(state): State) -> Response {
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
                && tx.send(Ok(web::Bytes::from(frame))).await.is_err()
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

async fn api_models_inventory(State(state): State) -> Json<Value> {
    let (catalog, combos, raw) = models_inputs(&state);
    Json(dashboard_models::inventory_view(&catalog, &combos, &raw))
}

async fn api_models_routable(State(state): State) -> Json<Value> {
    let (catalog, combos, raw) = models_inputs(&state);
    Json(dashboard_models::routable_view(&catalog, &combos, &raw))
}

async fn api_models_list(State(state): State) -> Json<Value> {
    let (catalog, combos, raw) = models_inputs(&state);
    Json(dashboard_models::models_list_view(
        &catalog,
        &combos,
        &raw,
        &pricing_snapshot(&state),
        &synced_snapshot(&state),
    ))
}

async fn api_models_meta(State(state): State) -> Json<Value> {
    let (catalog, _, raw) = models_inputs(&state);
    Json(dashboard_models::meta_view(
        &catalog,
        &raw,
        &synced_snapshot(&state),
    ))
}

async fn api_models_disabled(State(state): State) -> Json<Value> {
    let (_, _, raw) = models_inputs(&state);
    Json(dashboard_models::disabled_view(&raw))
}

async fn api_models_alias(State(state): State) -> Json<Value> {
    let (_, _, raw) = models_inputs(&state);
    Json(dashboard_models::alias_view(&raw))
}

async fn api_models_custom(State(state): State) -> Json<Value> {
    let (_, _, raw) = models_inputs(&state);
    Json(dashboard_models::custom_view(&raw))
}

async fn api_models_deprecations(State(state): State, uri: Uri) -> Json<Value> {
    let (_, _, raw) = models_inputs(&state);
    let provider = dashboard::query_get(uri.query(), "provider");
    Json(dashboard_models::deprecations_view(&raw, &provider))
}

async fn api_models_health(State(state): State) -> Json<Value> {
    let (_, _, raw) = models_inputs(&state);
    Json(dashboard_models::health_view(&raw))
}

async fn api_models_caps(State(state): State, uri: Uri) -> Response {
    let (catalog, _, raw) = models_inputs(&state);
    let provider = dashboard::query_get(uri.query(), "provider");
    let (status, view) =
        dashboard_models::caps_view(&catalog, &raw, &provider, &synced_snapshot(&state));
    reply_response(
        status,
        Some("application/json"),
        view.to_string().into_bytes(),
    )
}

async fn api_models_route_check(State(state): State, uri: Uri) -> Response {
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

async fn api_console_logs(State(state): State, uri: Uri) -> Json<Value> {
    let limit = dashboard::query_get(uri.query(), "limit")
        .parse::<usize>()
        .unwrap_or(0);
    Json(dashboard_models::console_logs_view(
        &console_log_path(&state),
        limit,
        now_ms(),
    ))
}

async fn api_console_level(State(state): State) -> Json<Value> {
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

async fn api_console_stream(State(state): State) -> Response {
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
                    .send(Ok(web::Bytes::from(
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
                    && tx.send(Ok(web::Bytes::from(frame))).await.is_err()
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
                        if tx.send(Ok(web::Bytes::from(frame))).await.is_err() {
                            return;
                        }
                    }
                }
                if fresh.is_empty()
                    && ticks.is_multiple_of(25)
                    && tx.send(Ok(web::Bytes::from(": ping\n\n"))).await.is_err()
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

async fn api_model_breakers(State(state): State) -> Json<Value> {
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

/// Catalog TTL: upstream caches its catalog index 5 minutes
/// (opencode catalog-identity.ts); stale catalog is served when a
/// refresh fails, seed only before any successful fetch.
const CATALOG_TTL_MS: i64 = 5 * 60_000;

async fn fetch_catalog(state: &AppState) -> Vec<ModelDef> {
    let cached_models = state.catalog.lock().ok().and_then(|cached| cached.clone());
    if let Some(models) = &cached_models
        && now_ms() - state.catalog_fetched_ms.load(Ordering::Relaxed) < CATALOG_TTL_MS
    {
        return models.clone();
    }
    if state.catalog_refreshing.swap(true, Ordering::SeqCst) {
        // Refresh already in flight: serve cached_models/seed, never wedge.
        return cached_models.unwrap_or_else(zen_seed_models);
    }
    let fetched = fetch_catalog_live(state).await;
    let kilo = fetch_kilo_catalog_live(state).await;
    let models = match (fetched, kilo, cached_models) {
        (Some(mut zen), kilo, _) => {
            if let Some(kilo) = kilo {
                zen.extend(kilo);
            }
            zen
        }
        (None, Some(kilo), Some(cached_models)) => {
            let mut models: Vec<ModelDef> = cached_models
                .into_iter()
                .filter(|m| m.source != "kilo")
                .collect();
            models.extend(kilo);
            models
        }
        (None, None, Some(cached_models)) => cached_models,
        (None, kilo, None) => {
            let mut models = zen_seed_models();
            if let Some(kilo) = kilo {
                models.extend(kilo);
            }
            models
        }
    };
    if let Ok(mut cached) = state.catalog.lock() {
        *cached = Some(models.clone());
    }
    state.catalog_fetched_ms.store(now_ms(), Ordering::Relaxed);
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
        .headers(to_header_map(&state.kilo_config.catalog_headers()))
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

/// Engine lane for the 401 envelope: `OpenAI` shape for
/// chat/models, Anthropic shape for messages, Responses shape
/// (param/retryable) for responses. Messages are Go's
/// `RequireApiKey` strings verbatim on every lane.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthLane {
    OpenAi,
    Anthropic,
    Responses,
}

fn auth_refusal(
    lane: AuthLane,
    status: u16,
    message: &str,
    retry_after_secs: Option<u64>,
) -> Response {
    let mut response = match lane {
        AuthLane::Anthropic => anthropic_error_response(status, message),
        AuthLane::OpenAi => {
            let (typ, code) = match status {
                401 => ("authentication_error", "invalid_api_key"),
                429 => ("rate_limit_error", "rate_limit_exceeded"),
                503 => ("api_error", "service_unavailable"),
                _ => ("api_error", "internal_server_error"),
            };
            reply_response(
                status,
                Some("application/json"),
                json!({"error": {"message": message, "type": typ, "code": code}})
                    .to_string()
                    .into_bytes(),
            )
        }
        AuthLane::Responses => {
            let (typ, code) = match status {
                401 => ("authentication_error", "invalid_api_key"),
                429 => ("rate_limit_error", "rate_limit_exceeded"),
                503 => ("api_error", "service_unavailable"),
                _ => ("api_error", "internal_server_error"),
            };
            reply_response(
                status,
                Some("application/json"),
                json!({"error": {
                    "message": message, "type": typ, "param": null,
                    "code": code, "retryable": status == 429 || status == 503,
                }})
                .to_string()
                .into_bytes(),
            )
        }
    };
    if let Some(secs) = retry_after_secs
        && let Ok(value) = header::HeaderValue::from_str(&secs.to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

/// 1a-ii enforcement gate for one engine request. Stored
/// count > 0 enforces with no loopback exemption; zero stored
/// keys is auth off (`Ok(None)`, local-no-key attribution).
/// A keys store that could not open (corrupt/unreadable DB)
/// fails closed with a named 503 — never open. Failed
/// attempts feed the per-IP backoff (429 + `Retry-After`
/// past the threshold); a correct key always works and
/// clears the window. The presented secret is never logged,
/// echoed, or recorded; failed auth carries no `apiKeyId`.
fn authenticate(
    state: &AppState,
    req: &HttpRequest,
    lane: AuthLane,
    stream_request: bool,
) -> Result<Option<keys::AuthIdentity>, Box<Response>> {
    let header = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok());
    let presented = keys::extract_presented(
        header("authorization"),
        header("x-api-key"),
        req.uri().query(),
        stream_request,
    );
    let verdict = match state.keys.lock() {
        Ok(mut guard) => match guard.as_mut() {
            Some(store) => store.authenticate(presented.as_deref(), now_ms()),
            // Absent DB opens empty at boot (auth off); a
            // store that failed to open is corrupt/unreadable
            // and fails closed.
            None => keys::AuthVerdict::StoreDown,
        },
        Err(_) => keys::AuthVerdict::StoreDown,
    };
    let peer = req
        .peer_addr()
        .map_or(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), |a| {
            a.ip()
        });
    match verdict {
        keys::AuthVerdict::Off => Ok(None),
        keys::AuthVerdict::Allowed(identity) => {
            if let Ok(mut backoff) = state.auth_backoff.lock() {
                backoff.record_success(peer);
            }
            Ok(Some(identity))
        }
        keys::AuthVerdict::StoreDown => Err(Box::new(auth_refusal(
            lane,
            503,
            keys::MSG_STORE_DOWN,
            None,
        ))),
        refusal => {
            let retry = state
                .auth_backoff
                .lock()
                .ok()
                .and_then(|mut backoff| backoff.record_failure(peer, now_ms()));
            // Count-only attribution: no apiKeyId, no secret.
            tracing::warn!(
                peer = %peer,
                backoff = retry.is_some(),
                "client-key authentication failed"
            );
            let message = refusal.refusal_message().unwrap_or(keys::MSG_INVALID);
            match retry {
                Some(secs) => Err(Box::new(auth_refusal(
                    lane,
                    429,
                    keys::MSG_BACKOFF,
                    Some(secs),
                ))),
                None => Err(Box::new(auth_refusal(lane, 401, message, None))),
            }
        }
    }
}

/// Whether a chat-shaped request body asks for streaming
/// (the only turns a query-string key may authenticate).
fn body_stream_flag(body: &str) -> bool {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| value.get("stream").and_then(Value::as_bool))
        .unwrap_or(false)
}

async fn models(req: HttpRequest, State(state): State) -> Response {
    if let Err(refusal) = authenticate(&state, &req, AuthLane::OpenAi, false) {
        return *refusal;
    }
    let models = fetch_catalog(&state).await;
    let user = pricing_snapshot(&state);
    let synced = synced_snapshot(&state);
    let mut data: Vec<Value> = models
        .iter()
        .map(|m| {
            // Go /v1/models entry: capabilities +
            // context_length/max_completion_tokens mirrors,
            // synced snapshot overlaid fill-only.
            let (caps, context, output) = dashboard_models::model_capabilities_value(m, &synced);
            let mut object = json!({
                "id": m.id,
                "object": "model",
                "owned_by": m.source,
                "capabilities": caps,
                "context_length": context,
                "max_completion_tokens": output,
            });
            if m.reasoning {
                object["thinking_levels"] = json!(["none", "low", "medium", "high"]);
            }
            if let Some(pricing) = dashboard_models::model_pricing_value(
                &router_core::pricing::canonical_provider(&m.source),
                &m.id,
                &user,
                &synced,
            ) {
                object["pricing"] = pricing;
            }
            object
        })
        .collect();
    // Stored combos are listed as combo/<name> and execute with
    // member-order failover in the forward path. Pricing
    // inherits from the first leaf, as in Go.
    let combos = stored_snapshot(&state).combos;
    for combo in &combos {
        let mut object = json!({
            "id": router_core::config_store::combo_id(&combo.name),
            "object": "model",
            "owned_by": "combo",
        });
        if let Some((caps, context, output)) =
            dashboard_models::combo_capabilities_value(&models, &combos, combo, &synced)
        {
            object["capabilities"] = caps;
            object["context_length"] = json!(context);
            object["max_completion_tokens"] = json!(output);
        }
        if let Some(pricing) =
            dashboard_models::combo_pricing_value(&models, &combos, combo, &user, &synced)
        {
            object["pricing"] = pricing;
        }
        data.push(object);
    }
    Json(json!({ "object": "list", "data": data })).into_response()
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
    let status = StatusCode::from_u16(u16::try_from(error.status).unwrap_or(500))
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut builder = HttpResponse::build(status);
    builder.content_type("application/json");
    for (key, value) in retry_headers(&error) {
        if let (Ok(name), Ok(value)) = (
            header::HeaderName::from_bytes(key.as_bytes()),
            header::HeaderValue::from_str(&value),
        ) {
            builder.insert_header((name, value));
        }
    }
    builder.body(body.to_string())
}

/// RTK savings for one request, recorded on the main/judge
/// activity row only (legs stay zero: RTK ran once pre-combo,
/// counting it per leg would double count). Counts only.
#[derive(Clone, Default)]
struct RtkSavings {
    tokens_saved: i64,
    original_tokens: i64,
    categories: rtk::CategoryCounts,
}

/// One fusion panel leg's activity row data (recorded before
/// the judge row; requested model is the combo, model is the
/// leg). Cost is priced at leg completion so dashboard totals
/// sum legs + judge while client usage stays judge-only.
#[derive(Clone)]
struct ActivityLeg {
    model: String,
    upstream: String,
    input_tokens: i64,
    output_tokens: i64,
    cached_tokens: i64,
    cost: f64,
    duration_ms: i64,
    status: String,
    status_code: Option<i64>,
}

/// A buffered upstream reply, before wire translation.
#[derive(Clone)]
struct UpstreamReply {
    status: u16,
    content_type: Option<String>,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
    model_id: String,
    /// Serving upstream id (`zen`/`kilo`), for activity.
    source: String,
    responses_wire: bool,
    extra_activity: Vec<ActivityLeg>,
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
    extra_activity: Box<[ActivityLeg]>,
    /// Outbound guardrail block (451): lanes answer the exact
    /// Go envelope instead of their lane error shape, and the
    /// failure is non-retryable by construction (the scan runs
    /// after every combo/fusion attempt, on the final reply).
    guardrail_blocked: bool,
}

fn forward_error(status: i64, message: String) -> ForwardError {
    ForwardError {
        status,
        message,
        typ: String::new(),
        retry_after_ms: 0,
        model: String::new(),
        source: String::new(),
        extra_activity: Box::default(),
        guardrail_blocked: false,
    }
}

fn forward_error_for(model: &ModelDef, status: i64, message: String) -> ForwardError {
    let mut error = forward_error(status, message);
    error.model.clone_from(&model.id);
    error.source.clone_from(&model.source);
    error
}

async fn chat_completions(
    req: HttpRequest,
    State(state): State,
    caller_headers: CallerHeaders,
    body: String,
) -> Response {
    let started = std::time::Instant::now();
    let identity = match authenticate(&state, &req, AuthLane::OpenAi, body_stream_flag(&body)) {
        Ok(identity) => identity,
        Err(refusal) => return *refusal,
    };
    let body = match guardrails_apply(&state, identity.as_ref(), body) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let Some(parsed) = parse_request_body(&body) else {
        return error_response(400, "", "invalid request body", 0);
    };
    match forward_chat(
        &state,
        &caller_headers,
        &parsed,
        "chat",
        started,
        identity.as_ref(),
    )
    .await
    {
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
        Err(e) if e.guardrail_blocked => guardrails_outbound_block_response(),
        Err(e) => error_response(e.status, &e.typ, &e.message, e.retry_after_ms),
    }
}

fn reply_response(status: u16, content_type: Option<&str>, body: Vec<u8>) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut builder = HttpResponse::build(status);
    if let Some(content_type) = content_type
        && let Ok(value) = header::HeaderValue::from_str(content_type)
    {
        builder.insert_header((header::CONTENT_TYPE, value));
    }
    builder.body(body)
}

/// Resolve the model/combo and forward one chat-shaped body with
/// same-model retry (429/5xx, Retry-After/backoff within the
/// stored retry budget) and failover (combo order, else
/// closest-shape pick), per bansos `forward`. Decision cores are
/// recorded in `porting/README.md`.
/// One calculation: the ledger cost is the seed estimate over
/// the pricing token counts; free and unpriced turns record
/// zero, as does a non-finite total.
fn activity_cost(
    state: &AppState,
    reply: &UpstreamReply,
    usage: Option<dashboard::TokenUsage>,
) -> f64 {
    usage.map_or(0.0, |u| {
        pricing_seed(state, &reply.source, &reply.model_id)
            .estimate(router_core::pricing::TokenCounts {
                prompt_tokens: u.input,
                completion_tokens: u.output,
                cached_tokens: u.cached,
                cache_creation_tokens: u.cache_creation,
                cache_creation_1h_tokens: u.cache_creation_1h,
                reasoning_tokens: u.reasoning,
            })
            .map_or(
                0.0,
                |(_, total)| if total.is_finite() { total } else { 0.0 },
            )
    })
}

/// Forward + activity recording: in-flight registration while
/// the attempt driver runs, then one completed/error event
/// (`recordCompletion`/`recordError` in the original).
#[allow(clippy::too_many_lines)] // activity recording driver
#[allow(clippy::result_large_err)] // error carries fusion leg activity
async fn forward_chat(
    state: &std::sync::Arc<AppState>,
    caller_headers: &CallerHeaders,
    parsed: &router_translator::value::Value,
    kind: &str,
    started: std::time::Instant,
    identity: Option<&keys::AuthIdentity>,
) -> Result<UpstreamReply, ForwardError> {
    let (api_key_id, api_key_name, api_key_display) = identity.map_or_else(
        || (String::new(), String::new(), String::new()),
        |identity| {
            (
                identity.id.clone(),
                identity.name.clone(),
                identity.display.clone(),
            )
        },
    );
    let requested = parsed
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("big-pickle")
        .to_string();
    let client = dashboard::detect_harness(
        caller_headers
            .get("x-9router-client")
            .and_then(|v| v.to_str().ok()),
        caller_headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok()),
    );
    let source_of = |model: &str| {
        failover::resolve_entry(&catalog_snapshot(state), model)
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
    let (mut result, savings) = forward_chat_inner(state, caller_headers, parsed, identity).await;
    // Outbound guardrails (non-stream only): scan the final
    // reply once, after every combo/fusion attempt, so a
    // block is non-retryable by construction (no failover
    // leg ever sees refused content). The reply normalizes
    // to chat shape first (forced-stream SSE folds, responses
    // wire decodes); masking rewrites that shape and each
    // lane renders its wire shape from it. Unmutated replies
    // keep their original bytes. Streaming responses are
    // not scanned (no audit either — stated remainder), and
    // upstream error replies pass unscanned.
    let stream_requested = parsed
        .get("stream")
        .and_then(TtValue::as_bool)
        .unwrap_or(false);
    let mut guardrail_block: Option<(Option<dashboard::TokenUsage>, f64)> = None;
    if !stream_requested
        && guardrails_enabled_now(state)
        && let Ok(reply) = &mut result
        && (200..300).contains(&reply.status)
    {
        let (norm_status, _norm_ct, norm_body) = transform_chat_reply(reply.clone(), parsed);
        if (200..300).contains(&norm_status) {
            let norm_text = String::from_utf8_lossy(&norm_body);
            match guardrails_outbound(state, identity, &requested, &norm_text) {
                guardrails::Verdict::Pass => {}
                guardrails::Verdict::Masked(masked) => {
                    reply.body = masked.into_bytes();
                    reply.content_type = Some("application/json".to_string());
                    reply.responses_wire = false;
                }
                guardrails::Verdict::Block => {
                    let usage = usage_from_reply(reply);
                    let cost = activity_cost(state, reply, usage);
                    guardrail_block = Some((usage, cost));
                    let mut error = forward_error(
                        451,
                        "Response blocked by a configured guardrail policy.".to_string(),
                    );
                    error.typ = "guardrail_error".to_string();
                    error.model.clone_from(&reply.model_id);
                    error.source.clone_from(&reply.source);
                    error.extra_activity =
                        std::mem::take(&mut reply.extra_activity).into_boxed_slice();
                    error.guardrail_blocked = true;
                    result = Err(error);
                }
            }
        }
    }
    let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    if let Ok(mut store) = state.activity.lock() {
        store.end_request(flight);
        // Fusion panel legs record before the judge/main row:
        // requested = combo, model = leg, cost sums into
        // dashboard totals; client usage stays judge-only.
        let legs: &[ActivityLeg] = match &result {
            Ok(reply) => &reply.extra_activity,
            Err(error) => &error.extra_activity,
        };
        for leg in legs {
            store.record(
                activity::Input {
                    kind: kind.to_string(),
                    model: leg.model.clone(),
                    requested_model: requested.clone(),
                    upstream: leg.upstream.clone(),
                    input_tokens: leg.input_tokens,
                    output_tokens: leg.output_tokens,
                    cached_tokens: Some(leg.cached_tokens),
                    cost: leg.cost,
                    duration_ms: leg.duration_ms,
                    status: leg.status.clone(),
                    status_code: leg.status_code,
                    client: client.clone(),
                    api_key_id: api_key_id.clone(),
                    api_key_name: api_key_name.clone(),
                    api_key_display: api_key_display.clone(),
                    ..activity::Input::default()
                },
                now_ms(),
            );
        }
        match &result {
            Ok(reply) => {
                let usage = usage_from_reply(reply);
                let cost = activity_cost(state, reply, usage);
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
                        cache_creation_tokens: usage.map(|u| u.cache_creation),
                        cache_creation_1h_tokens: usage.map(|u| u.cache_creation_1h),
                        reasoning_tokens: usage.map(|u| u.reasoning),
                        cost,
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
                        tokens_saved: savings.tokens_saved,
                        rtk_original_tokens: savings.original_tokens,
                        rtk_category_counts: savings.categories.clone(),
                        api_key_id: api_key_id.clone(),
                        api_key_name: api_key_name.clone(),
                        api_key_display: api_key_display.clone(),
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
                // Guardrail-blocked turn: the provider did the
                // work, so usage/cost stay on the error row
                // (truthful billing, no fabricated success);
                // finish_reason names the refusal.
                let (usage, cost) = guardrail_block.unwrap_or((None, 0.0));
                store.record(
                    activity::Input {
                        kind: kind.to_string(),
                        model,
                        requested_model: requested.clone(),
                        upstream,
                        input_tokens: usage.map_or(0, |u| u.input),
                        output_tokens: usage.map_or(0, |u| u.output),
                        cached_tokens: usage.map(|u| u.cached),
                        cache_creation_tokens: usage.map(|u| u.cache_creation),
                        cache_creation_1h_tokens: usage.map(|u| u.cache_creation_1h),
                        reasoning_tokens: usage.map(|u| u.reasoning),
                        cost,
                        duration_ms,
                        status: "error".to_string(),
                        status_code: Some(error.status),
                        finish_reason: if error.guardrail_blocked {
                            "guardrail_blocked".to_string()
                        } else {
                            String::new()
                        },
                        client,
                        tokens_saved: savings.tokens_saved,
                        rtk_original_tokens: savings.original_tokens,
                        rtk_category_counts: savings.categories.clone(),
                        api_key_id,
                        api_key_name,
                        api_key_display,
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

/// Per-combo execution config parsed from raw stored config:
/// strategy entry (`comboStrategies[name]`: judge/smart
/// fields) plus meta (`comboMeta[name]`: customPrompt /
/// fallbackStatusCodes, dashboard-writes unit).
#[derive(Default)]
struct ComboExecCfg {
    judge_model: String,
    smart_policy: String,
    session_sticky: Option<bool>,
    confidence_threshold: Option<f64>,
    router_model: String,
    custom_prompt: String,
    fallback_codes: Option<Vec<i64>>,
}

fn parse_combo_exec_cfg(raw: &serde_json::Map<String, Value>, combo_name: &str) -> ComboExecCfg {
    let entry = raw
        .get("comboStrategies")
        .and_then(Value::as_object)
        .and_then(|all| all.get(combo_name))
        .and_then(Value::as_object);
    let meta = raw
        .get("comboMeta")
        .and_then(Value::as_object)
        .and_then(|all| all.get(combo_name))
        .and_then(Value::as_object);
    let text = |obj: Option<&serde_json::Map<String, Value>>, key: &str| {
        obj.and_then(|o| o.get(key))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let fallback_codes = meta
        .and_then(|o| o.get("fallbackStatusCodes"))
        .and_then(Value::as_array)
        .map(|codes| codes.iter().filter_map(Value::as_i64).collect::<Vec<i64>>())
        .filter(|codes| !codes.is_empty());
    ComboExecCfg {
        judge_model: text(entry, "judgeModel"),
        smart_policy: text(entry, "smartPolicy").to_lowercase(),
        session_sticky: entry
            .and_then(|o| o.get("sessionSticky"))
            .and_then(Value::as_bool),
        confidence_threshold: entry
            .and_then(|o| o.get("confidenceThreshold"))
            .and_then(Value::as_f64),
        router_model: text(entry, "routerModel"),
        custom_prompt: text(meta, "customPrompt"),
        fallback_codes,
    }
}

/// Options threaded into the attempt driver by combo
/// execution (cheap wins + smart pin clearing).
#[derive(Default)]
struct AttemptOpts {
    /// Per-combo fallback trigger override (valid non-empty
    /// only; absent/invalid fails open to global semantics).
    trigger_override: Option<Vec<i64>>,
    /// Sticky strategy: attempt the sticky head before any
    /// capability/cooldown float (cheap win).
    sticky_precedence: bool,
    /// Smart pin `(combo, session, model_key)` cleared when
    /// that model fails transiently.
    smart_pin: Option<(String, String, String)>,
}

fn clear_smart_pin(state: &AppState, opts: &AttemptOpts, current: &ModelDef) {
    if let Some((combo, session, key)) = &opts.smart_pin
        && *key == failover::model_key(current)
        && let Ok(mut store) = state.smart_sticky.lock()
    {
        store.clear(combo, session);
    }
}

/// Bare disabled ids for a lane from raw `disabledModels`
/// buckets (every spelling contributes; lane prefixes
/// stripped), Go availability-filter shape.
fn disabled_bare_ids(raw: &serde_json::Map<String, Value>, spellings: &[&str]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(buckets) = raw.get("disabledModels").and_then(Value::as_object) else {
        return out;
    };
    for spelling in spellings {
        let Some(ids) = buckets.get(*spelling).and_then(Value::as_array) else {
            continue;
        };
        for id in ids.iter().filter_map(Value::as_str) {
            let mut bare = id.trim();
            for prefix in spellings {
                if let Some(rest) = bare.strip_prefix(&format!("{prefix}/")) {
                    bare = rest;
                    break;
                }
            }
            if !bare.is_empty() {
                out.insert(bare.to_string());
            }
        }
    }
    out
}

fn model_disabled(raw: &serde_json::Map<String, Value>, model: &ModelDef) -> bool {
    let spellings: &[&str] = match model.source.as_str() {
        "zen" => &["oc", "opencode", "zen"],
        "kilo" => &["kc", "kilocode", "kilo"],
        _ => return false,
    };
    disabled_bare_ids(raw, spellings).contains(&model.id)
}

#[allow(clippy::result_large_err)] // error carries fusion leg activity
fn attach_legs(
    result: Result<UpstreamReply, ForwardError>,
    legs: Vec<ActivityLeg>,
) -> Result<UpstreamReply, ForwardError> {
    match result {
        Ok(mut reply) => {
            let mut extra = legs;
            extra.extend(reply.extra_activity);
            reply.extra_activity = extra;
            Ok(reply)
        }
        Err(mut error) => {
            let mut extra = legs;
            extra.extend(std::mem::take(&mut error.extra_activity).into_vec());
            error.extra_activity = extra.into_boxed_slice();
            Err(error)
        }
    }
}

struct PanelLeg {
    index: usize,
    duration_ms: i64,
    outcome: Result<UpstreamReply, ForwardError>,
    text: String,
    ok: bool,
}

/// Fusion driver (Go `handleFusionChat`, cap 5 + judge per
/// Jayden): availability-filter, cap with named skip log,
/// parallel buffered panel legs under quorum/grace/hard
/// collector, anonymized judge prompt on the original body
/// (stream/tools restored), per-leg activity + judge row.
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_lines)] // combo execution driver
#[allow(clippy::result_large_err)] // error carries fusion leg activity
async fn fusion_driver(
    state: &std::sync::Arc<AppState>,
    caller_headers: &CallerHeaders,
    body: &router_translator::value::Value,
    combo: &router_core::config_store::Combo,
    catalog: &[ModelDef],
    combos: &[router_core::config_store::Combo],
    cfg: &ComboExecCfg,
    raw: &serde_json::Map<String, Value>,
    requested: &str,
) -> Result<UpstreamReply, ForwardError> {
    if combo.models.iter().all(|m| m.trim().is_empty()) {
        return Err(forward_error(400, "fusion combo has no models".to_string()));
    }
    let queue = failover::combo_queue(combo, catalog, combos).unwrap_or_default();
    let available: Vec<ModelDef> = queue
        .into_iter()
        .filter(|model| !model_disabled(raw, model))
        .collect();
    if available.is_empty() {
        return Err(forward_error(
            503,
            "all fusion combo models are currently disabled or unavailable".to_string(),
        ));
    }
    // Judge resolves even beyond the cap; unresolved is a
    // 502 before any panel quota burns (Go resolves after
    // the panel and clears an unavailable custom judge to
    // panel[0] — classified divergence, scope plan wins).
    let judge = if cfg.judge_model.is_empty() {
        None
    } else {
        match failover::resolve_entry(catalog, &cfg.judge_model) {
            Some(found) => Some(found.clone()),
            None => {
                return Err(forward_error(
                    502,
                    format!("unresolved judge model: {}", cfg.judge_model),
                ));
            }
        }
    };
    let (panel, skipped) = combo_exec::select_panel(&available, combo_exec::PANEL_CAP);
    if !skipped.is_empty() {
        tracing::warn!(
            combo = %combo.name,
            cap = combo_exec::PANEL_CAP,
            skipped = %skipped
                .iter()
                .map(failover::model_key)
                .collect::<Vec<_>>()
                .join(", "),
            "fusion panel cap reached; beyond-cap members skipped"
        );
    }
    tracing::info!(
        combo = %combo.name,
        panel = panel.len(),
        judge = %judge.as_ref().map_or_else(|| panel[0].id.clone(), |j| j.id.clone()),
        "fusion panel fan-out (quota amplification: panel legs + judge)"
    );
    let opts = AttemptOpts {
        trigger_override: cfg.fallback_codes.clone(),
        ..AttemptOpts::default()
    };
    if panel.len() == 1 {
        return attempt_driver(
            state,
            caller_headers,
            body,
            panel,
            catalog,
            requested,
            &opts,
        )
        .await;
    }
    let panel_body = combo_exec::panel_body(body);
    let mut joinset = tokio::task::JoinSet::new();
    for (index, model) in panel.iter().enumerate() {
        let state = state.clone();
        let headers = caller_headers.clone();
        let model = model.clone();
        let leg_body = panel_body.clone();
        joinset.spawn(async move {
            let started = std::time::Instant::now();
            let outcome = send_once(&state, &headers, &model, leg_body).await;
            let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
            let (text, ok) = match &outcome {
                Ok(reply) if reply.status < 400 => {
                    let text = combo_exec::extract_panel_text(&reply.body);
                    let ok = !text.trim().is_empty()
                        && failover::envelope_error(&reply.body, reply.content_type.as_deref())
                            .is_none()
                        && failover::peek_stream_error(&reply.body, reply.content_type.as_deref())
                            .is_empty();
                    (text, ok)
                }
                _ => (String::new(), false),
            };
            PanelLeg {
                index,
                duration_ms,
                outcome,
                text,
                ok,
            }
        });
    }
    let start_ms = now_ms();
    let mut collector = combo_exec::PanelCollector::new(
        panel.len(),
        combo_exec::FUSION_MIN_PANEL,
        combo_exec::FUSION_GRACE_MS,
        combo_exec::FUSION_HARD_MS,
        start_ms,
    );
    let mut settled: BTreeMap<usize, PanelLeg> = BTreeMap::new();
    while !joinset.is_empty() && !collector.expired(now_ms()) {
        let wait = (collector.next_deadline() - now_ms()).max(0);
        match tokio::time::timeout(
            std::time::Duration::from_millis(u64::try_from(wait).unwrap_or(0)),
            joinset.join_next(),
        )
        .await
        {
            Ok(Some(Ok(leg))) => {
                let done = collector.on_settled(leg.ok, now_ms());
                settled.insert(leg.index, leg);
                if done {
                    break;
                }
            }
            Ok(Some(Err(_))) => {
                if collector.on_settled(false, now_ms()) {
                    break;
                }
            }
            Ok(None) | Err(_) => break,
        }
    }
    joinset.abort_all();
    let elapsed_ms = now_ms() - start_ms;
    let mut legs: Vec<ActivityLeg> = Vec::new();
    let mut answers: Vec<(String, String)> = Vec::new();
    let mut answer_models: Vec<ModelDef> = Vec::new();
    for (index, model) in panel.iter().enumerate() {
        match settled.remove(&index) {
            Some(leg) => {
                let (usage, status_code) = match &leg.outcome {
                    Ok(reply) => (
                        usage_from_reply(reply),
                        (reply.status >= 400).then_some(i64::from(reply.status)),
                    ),
                    Err(error) => (None, Some(error.status)),
                };
                let cost = leg
                    .outcome
                    .as_ref()
                    .map_or(0.0, |reply| activity_cost(state, reply, usage));
                legs.push(ActivityLeg {
                    model: model.id.clone(),
                    upstream: model.source.clone(),
                    input_tokens: usage.map_or(0, |u| u.input),
                    output_tokens: usage.map_or(0, |u| u.output),
                    cached_tokens: usage.map_or(0, |u| u.cached),
                    cost,
                    duration_ms: leg.duration_ms,
                    status: if leg.ok { "ok" } else { "error" }.to_string(),
                    status_code,
                });
                if leg.ok {
                    answers.push((failover::model_key(model), leg.text));
                    answer_models.push(model.clone());
                }
            }
            None => legs.push(ActivityLeg {
                model: model.id.clone(),
                upstream: model.source.clone(),
                input_tokens: 0,
                output_tokens: 0,
                cached_tokens: 0,
                cost: 0.0,
                duration_ms: elapsed_ms,
                status: "error".to_string(),
                status_code: None,
            }),
        }
    }
    if answers.is_empty() {
        let mut error = forward_error(503, "all fusion panel models failed".to_string());
        error.extra_activity = legs.into_boxed_slice();
        return Err(error);
    }
    if answers.len() == 1 {
        // One answer: re-dispatch the original body to that
        // model (Go), legs still recorded.
        let result = attempt_driver(
            state,
            caller_headers,
            body,
            answer_models,
            catalog,
            requested,
            &opts,
        )
        .await;
        return attach_legs(result, legs);
    }
    let judge_model = judge.unwrap_or_else(|| panel[0].clone());
    let judge_body = combo_exec::append_user_turn(body, &combo_exec::build_judge_prompt(&answers));
    let result = attempt_driver(
        state,
        caller_headers,
        &judge_body,
        vec![judge_model],
        catalog,
        requested,
        &opts,
    )
    .await;
    attach_legs(result, legs)
}

/// System One evaluation via the Zen fingerprint client +
/// identity snapshot. Only the latest user turn (capped)
/// leaves the router; latency/decision logged, never the
/// state text. Every failure is `None` (fail open).
async fn systemone_eval(
    state: &std::sync::Arc<AppState>,
    caller_headers: &CallerHeaders,
    router: &ModelDef,
    state_text: &str,
    criteria: &router_translator::value::Value,
) -> Option<combo_exec::SmartChoice> {
    let started = std::time::Instant::now();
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
        store
            .opencode_headers(Some(&caller), false, now_ms())
            .ok()?
    };
    let mut headers: BTreeMap<String, String> = headers
        .into_iter()
        .map(|(k, v)| (k.to_lowercase(), v))
        .collect();
    headers.insert("content-type".to_string(), "application/json".to_string());
    let criteria: Value = serde_json::from_str(&criteria.to_json_string()).ok()?;
    let payload = json!({
        "model": router.id,
        "state": state_text,
        "questions": {
            "route": {
                "type": "choice",
                "instructions": "Which of these configured models is the most appropriate for this request?",
                "criteria": criteria,
            }
        }
    });
    let client = router_providers::fingerprint::bun_client().ok()?;
    let response = client
        .post(format!("{ZEN_MODELS_URL}/systemone"))
        .timeout(std::time::Duration::from_millis(
            combo_exec::SMART_TIMEOUT_MS,
        ))
        .headers(to_header_map(&headers))
        .body(payload.to_string())
        .send()
        .await
        .ok()?;
    let status = response.status().as_u16();
    let body = response.bytes().await.ok()?;
    let choice = if status == 200 {
        combo_exec::parse_smart_answer(&body)
    } else {
        None
    };
    tracing::info!(
        router = %router.id,
        status,
        latency_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX),
        decision = choice.as_ref().map_or("none", |c| c.choice.as_str()),
        "smart-router systemone evaluation"
    );
    choice
}

/// Smart ordering (Go `applySmartRouting`): strict pin
/// without evaluation, smart-switch re-evaluation above the
/// confidence floor, fresh/per-turn evaluation, every
/// failure fails open to stored order (or the retained pin).
/// Member ids are canonical model keys (Go orders stored
/// strings; classified divergence).
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_lines)] // combo execution driver
async fn smart_order(
    state: &std::sync::Arc<AppState>,
    caller_headers: &CallerHeaders,
    body: &router_translator::value::Value,
    combo: &router_core::config_store::Combo,
    queue: Vec<ModelDef>,
    catalog: &[ModelDef],
    cfg: &ComboExecCfg,
) -> (Vec<ModelDef>, Option<(String, String, String)>) {
    if queue.len() <= 1 {
        return (queue, None);
    }
    let keys: Vec<String> = queue.iter().map(failover::model_key).collect();
    let by_keys = |ordered: &[String]| -> Vec<ModelDef> {
        ordered
            .iter()
            .filter_map(|key| {
                queue
                    .iter()
                    .find(|model| failover::model_key(model) == *key)
                    .cloned()
            })
            .collect()
    };
    let pin_first = |model: &str| -> Vec<ModelDef> {
        let mut ordered = vec![model.to_string()];
        ordered.extend(keys.iter().filter(|k| *k != model).cloned());
        by_keys(&ordered)
    };
    let policy = if cfg.smart_policy.is_empty() {
        "smart"
    } else {
        cfg.smart_policy.as_str()
    };
    let session_sticky = cfg.session_sticky.unwrap_or(true);
    let per_turn = policy == "per-turn" || !session_sticky;
    let header_map: BTreeMap<String, String> = caller_headers
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|v| (k.as_str().to_lowercase(), v.to_string()))
        })
        .collect();
    let session = combo_exec::session_id(&header_map, body);
    let threshold = combo_exec::smart_threshold(policy, cfg.confidence_threshold);
    let pinned = if !per_turn && !session.is_empty() {
        state
            .smart_sticky
            .lock()
            .map_or(String::new(), |mut store| {
                store.get(&combo.name, &session, &keys, now_ms())
            })
    } else {
        String::new()
    };
    let pin_of = |model: &str| -> Option<(String, String, String)> {
        (!per_turn && !session.is_empty() && !model.is_empty())
            .then(|| (combo.name.clone(), session.clone(), model.to_string()))
    };
    if !pinned.is_empty() && policy == "strict" {
        tracing::info!(combo = %combo.name, model = %pinned, "smart-router strict lock");
        return (pin_first(&pinned), pin_of(&pinned));
    }
    let router_id = if cfg.router_model.is_empty() {
        combo_exec::SMART_DEFAULT_ROUTER
    } else {
        cfg.router_model.as_str()
    };
    let evaluate = async {
        let Some(router) = failover::resolve_entry(catalog, router_id) else {
            tracing::warn!(
                combo = %combo.name,
                router = %router_id,
                "smart-router router model unresolved in catalog; fail open to stored order"
            );
            return None;
        };
        let state_text = combo_exec::truncate_smart_state(&combo_exec::extract_smart_state(body));
        if state_text.is_empty() {
            return None;
        }
        let criteria = combo_exec::build_smart_criteria(&keys);
        systemone_eval(state, caller_headers, router, &state_text, &criteria).await
    };
    if !pinned.is_empty() {
        if let Some(choice) = evaluate.await {
            let conf = choice.confidence.unwrap_or(-1.0);
            if choice.choice != pinned && keys.contains(&choice.choice) && conf >= threshold {
                if let Ok(mut store) = state.smart_sticky.lock() {
                    store.set(&combo.name, &session, &choice.choice, now_ms());
                }
                tracing::info!(
                    combo = %combo.name,
                    from = %pinned,
                    to = %choice.choice,
                    confidence = conf,
                    threshold,
                    "smart-router switch"
                );
                let ordered = combo_exec::order_by_smart_choice(&keys, Some(&choice));
                return (by_keys(&ordered), pin_of(&choice.choice));
            }
        }
        tracing::info!(combo = %combo.name, model = %pinned, "smart-router retained pin");
        return (pin_first(&pinned), pin_of(&pinned));
    }
    let Some(choice) = evaluate.await else {
        return (queue, None);
    };
    if !keys.contains(&choice.choice) {
        return (queue, None);
    }
    let conf = choice.confidence.unwrap_or(-1.0);
    if threshold > 0.0 && conf >= 0.0 && conf < threshold {
        tracing::info!(
            combo = %combo.name,
            confidence = conf,
            threshold,
            "smart-router below threshold; stored order"
        );
        return (queue, pin_of(&choice.choice));
    }
    if !per_turn
        && !session.is_empty()
        && let Ok(mut store) = state.smart_sticky.lock()
    {
        store.set(&combo.name, &session, &choice.choice, now_ms());
    }
    tracing::info!(
        combo = %combo.name,
        model = %choice.choice,
        confidence = conf,
        "smart-router selected"
    );
    let ordered = combo_exec::order_by_smart_choice(&keys, Some(&choice));
    (by_keys(&ordered), pin_of(&choice.choice))
}

#[allow(clippy::too_many_lines)] // combo execution driver
#[allow(clippy::result_large_err)] // error carries fusion leg activity
async fn forward_chat_inner(
    state: &std::sync::Arc<AppState>,
    caller_headers: &CallerHeaders,
    parsed: &router_translator::value::Value,
    identity: Option<&keys::AuthIdentity>,
) -> (Result<UpstreamReply, ForwardError>, RtkSavings) {
    let requested = parsed
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("big-pickle")
        .to_string();
    let catalog = fetch_catalog(state).await;
    let combos = stored_snapshot(state).combos;
    let combo = failover::find_combo(&combos, &requested, |id| {
        failover::resolve_entry(&catalog, id).is_some()
    })
    .cloned();
    let mut body = parsed.clone();
    let mut savings = RtkSavings::default();
    // T1a style savers (Go applyTokenSavers persona order),
    // once per request before combo custom-prompt prefixing;
    // the X-9Router-Token-Saver opt-out header skips them.
    let bypass = caller_headers
        .get("x-9router-token-saver")
        .and_then(|v| v.to_str().ok())
        .is_some_and(tokensaver::token_saver_bypass_value);
    if !bypass {
        let stored = stored_snapshot(state);
        let raw = raw_config_map(&stored);
        // T1b RTK (Go applyTokenSavers order: RTK before the
        // style savers). Default off (plugin toggle); when
        // off or nothing compresses the body is untouched.
        if stored.plugins.rtk.enabled {
            let cfg = rtk::stored_config(&raw, &stored.plugins.rtk.level);
            let outcome = rtk::compress_messages(&body, &cfg);
            body = outcome.body;
            savings = RtkSavings {
                tokens_saved: outcome.tokens_saved,
                original_tokens: outcome.original_tokens,
                categories: outcome.categories,
            };
        }
        let scopes = tokensaver::resolve_caveman_scopes(raw.get("cavemanScopes"));
        let (caveman_enabled, caveman_level) = tokensaver::caveman_scoped(
            &scopes,
            stored.plugins.caveman.enabled,
            &stored.plugins.caveman.level,
            identity.map_or("", |identity| identity.id.as_str()),
            &requested,
        );
        let raw_str = |key: &str| {
            raw.get(key)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        let cfg = tokensaver::StyleSavers {
            caveman_enabled,
            caveman_level,
            caveman_language: raw_str("cavemanLanguage").unwrap_or_else(|| "en".to_string()),
            caveman_auto_clarity: raw
                .get("cavemanAutoClarity")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            caveman_input_mode: raw
                .get("cavemanInputMode")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            caveman_preserve_keywords: raw_str("cavemanPreserveKeywords").unwrap_or_default(),
            ponytail_enabled: stored.plugins.ponytail.enabled,
            ponytail_level: stored.plugins.ponytail.level.clone(),
            adhd_enabled: stored.plugins.adhd.enabled,
            adhd_level: stored.plugins.adhd.level.clone(),
        };
        // This lane's bodies are chat-shaped by here (Anthropic
        // and Responses lowered upstream), so the chat injector
        // is the live one; the Claude-slot injector is recorded
        // for the native shape.
        body = tokensaver::apply_style_savers(&body, &cfg, false);
    }
    let Some(combo) = &combo else {
        let result = attempt_driver(
            state,
            caller_headers,
            &body,
            Vec::new(),
            &catalog,
            &requested,
            &AttemptOpts::default(),
        )
        .await;
        return (result, savings);
    };
    // Strategy honouring (F1): per-combo raw strategy over
    // global, round-robin rotates start member per request.
    let raw = raw_config_map(&stored_snapshot(state));
    let entry = raw
        .get("comboStrategies")
        .and_then(Value::as_object)
        .and_then(|all| all.get(&combo.name))
        .and_then(Value::as_object);
    let strategy = entry
        .and_then(|entry| {
            entry
                .get("strategy")
                .or_else(|| entry.get("fallbackStrategy"))
        })
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            raw.get("comboStrategy")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or("fallback")
        .to_string();
    let rotation = state.combo_rotation.lock().map_or(0, |mut counters| {
        let counter = counters.entry(combo.name.clone()).or_insert(0);
        let current = *counter;
        *counter = counter.wrapping_add(1);
        current
    });
    let sticky_limit = entry
        .and_then(|entry| {
            entry
                .get("stickyLimit")
                .or_else(|| entry.get("stickyRoundRobinLimit"))
        })
        .and_then(Value::as_u64)
        .or_else(|| {
            raw.get("comboStickyRoundRobinLimit")
                .and_then(Value::as_u64)
        })
        .unwrap_or(1);
    if !failover::strategy_honoured(&strategy) {
        // Warn once per combo+strategy per process (Pax
        // critique): per-request warnings flood logs on
        // every chat. Count repeats; first warning names
        // strategy + fallback taken (stored order).
        static WARNED: Mutex<Option<BTreeMap<(String, String), u64>>> = Mutex::new(None);
        let (first, count) = WARNED.lock().map_or((true, 1), |mut guard| {
            let map = guard.get_or_insert_with(BTreeMap::new);
            let entry = map
                .entry((combo.name.clone(), strategy.clone()))
                .or_insert(0);
            *entry += 1;
            (*entry == 1, *entry)
        });
        if first {
            tracing::warn!(
                combo = %combo.name,
                strategy = %strategy,
                count,
                "combo strategy stored but not honoured yet; fallback: executing stored order (warned once per combo+strategy)"
            );
        }
    }
    let cfg = parse_combo_exec_cfg(&raw, &combo.name);
    if !cfg.custom_prompt.is_empty() {
        // Cheap win: combo customPrompt prefix-injects into
        // the system slot (chat/messages shapes; Anthropic
        // and Responses bodies arrive lowered to chat here).
        let (next, _) = combo_exec::inject_prefix_system(&body, &cfg.custom_prompt, false);
        body = next;
    }
    if strategy == "fusion" {
        let result = fusion_driver(
            state,
            caller_headers,
            &body,
            combo,
            &catalog,
            &combos,
            &cfg,
            &raw,
            &requested,
        )
        .await;
        return (result, savings);
    }
    let queue = match failover::combo_queue(combo, &catalog, &combos) {
        Ok(queue) => queue,
        Err(message) => return (Err(forward_error(400, message)), savings),
    };
    let mut opts = AttemptOpts {
        trigger_override: cfg.fallback_codes.clone(),
        sticky_precedence: strategy == "sticky",
        smart_pin: None,
    };
    let queue = if strategy == "smart" {
        let (ordered, pin) =
            smart_order(state, caller_headers, &body, combo, queue, &catalog, &cfg).await;
        opts.smart_pin = pin;
        ordered
    } else {
        failover::order_queue(
            queue,
            &strategy,
            rotation,
            usize::try_from(sticky_limit).unwrap_or(1),
        )
    };
    let result = attempt_driver(
        state,
        caller_headers,
        &body,
        queue,
        &catalog,
        &requested,
        &opts,
    )
    .await;
    (result, savings)
}

/// Attempt driver: same-model retry + failover over an
/// ordered queue (empty queue resolves `requested` itself).
#[allow(clippy::too_many_lines)] // attempt driver mirrors bansos forward
#[allow(clippy::result_large_err)] // error carries fusion leg activity
async fn attempt_driver(
    state: &std::sync::Arc<AppState>,
    caller_headers: &CallerHeaders,
    parsed: &router_translator::value::Value,
    queue: Vec<ModelDef>,
    catalog: &[ModelDef],
    requested: &str,
    opts: &AttemptOpts,
) -> Result<UpstreamReply, ForwardError> {
    let model = if let Some(first) = queue.first() {
        first.clone()
    } else if let Some(found) = failover::resolve_entry(catalog, requested) {
        found.clone()
    } else {
        return Err(forward_error(400, format!("unknown model: {requested}")));
    };

    let security_owned = stored_snapshot(state).security;
    let security = &security_owned;
    let allowed = failover::failover_allowed(
        caller_headers
            .get("x-9router-no-failover")
            .and_then(|v| v.to_str().ok()),
        security,
    );
    let mut tried: BTreeSet<String> = BTreeSet::from([failover::model_key(&model)]);
    let (needs_tools, needs_vision, _, _) = failover::capability(parsed, &model);
    for candidate in catalog {
        if failover::capability(parsed, candidate).2 {
            tried.insert(failover::model_key(candidate));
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
        tried.insert(failover::model_key(&next));
        *current = next;
    };
    if allowed && !opts.sticky_precedence && failover::capability(parsed, &current).2 {
        let what = failover::capability(parsed, &current).3;
        transient = Some(forward_error_for(
            &current,
            400,
            format!("model {} does not support {what}", current.id),
        ));
        if let Some(next) = failover::select_failover(
            &current,
            catalog,
            &tried,
            security,
            true,
            &queue,
            &cooling(state),
        ) {
            advance(next, &mut current, &mut tried);
        }
    }
    if allowed && !opts.sticky_precedence && current.id == model.id {
        let remaining = state.cooldowns.lock().map_or(0, |mut c| {
            if c.is_cooling_down(&failover::model_key(&current), now_ms()) {
                c.remaining_ms(&failover::model_key(&current), now_ms())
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
                catalog,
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
                clear_smart_pin(state, opts, &current);
                match failover::select_failover(
                    &current,
                    catalog,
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
                    extra_activity: Vec::new(),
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
                        "{} is a paid {} model and needs a signed-in account with credits or a BYOK route (set KILO_API_KEY, or kiloApiKey + kiloModels in ~/.9router-rs/config.json, then restart). Anonymous access only covers free models, rate-limited per IP.",
                        current.id, current.source
                    ),
                );
                error.typ = "authentication_error".to_string();
                return Err(error);
            }
            if let Some(triggers) = &opts.trigger_override
                && !combo_exec::trigger_advances(i64::from(reply.status), triggers)
            {
                return Err(forward_error_for(
                    &current,
                    i64::from(reply.status),
                    err_msg,
                ));
            }
            let classified = failover::transient_classify(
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
            )
            .or_else(|| {
                opts.trigger_override.as_ref().map(|_| failover::Transient {
                    wait_ms: 0,
                    mark: failover::MarkAction::None,
                })
            });
            let Some(classified) = classified else {
                return Err(forward_error_for(
                    &current,
                    i64::from(reply.status),
                    err_msg,
                ));
            };
            clear_smart_pin(state, opts, &current);
            let wait_ms = state
                .cooldowns
                .lock()
                .map_or(classified.wait_ms.max(0), |mut c| {
                    c.apply_mark(&failover::model_key(&current), classified, now_ms())
                });
            let mut error = forward_error_for(&current, i64::from(reply.status), err_msg);
            error.retry_after_ms = wait_ms;
            transient = Some(error);
            match failover::select_failover(
                &current,
                catalog,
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
            clear_smart_pin(state, opts, &current);
            match failover::select_failover(
                &current,
                catalog,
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
            clear_smart_pin(state, opts, &current);
            match failover::select_failover(
                &current,
                catalog,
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
/// One attempt, rotating across proxy pool URLs on proxy transport
/// failure or OpenCode free-tier refusal. Assigned proxies never
/// replay direct; rotation only moves to the next pool URL.
#[allow(clippy::result_large_err)]
async fn send_once(
    state: &std::sync::Arc<AppState>,
    caller_headers: &CallerHeaders,
    model: &ModelDef,
    parsed: router_translator::value::Value,
) -> Result<UpstreamReply, ForwardError> {
    const MAX_PROXY_STEPS: usize = 8;
    let mut refused: BTreeSet<String> = BTreeSet::new();
    let mut last_error: Option<ForwardError> = None;
    for step in 0..MAX_PROXY_STEPS {
        let target = if model.source == "kilo" {
            KILO_CHAT_URL.to_string()
        } else {
            format!("{ZEN_INFERENCE_URL}/chat/completions")
        };
        let plan = {
            let raw = fresh_raw(state);
            let mut rt = state
                .proxy_runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            proxy::resolve_proxy_plan(&raw, &mut rt, &model.source, &target, &refused, now_ms())
        };
        let is_assigned = matches!(plan, proxy::ProxyPlan::Assigned { .. });
        match send_once_with_plan(state, caller_headers, model, parsed.clone(), &plan).await {
            Ok(reply) => {
                if is_assigned
                    && proxy::is_free_tier_refusal(&model.source, reply.status, &reply.body)
                    && let proxy::ProxyPlan::Assigned { url, .. } = &plan
                {
                    refused.insert(url.clone());
                    let cooldown_ms =
                        proxy::retry_after_ms(&reply.headers).unwrap_or(proxy::DEFAULT_COOLDOWN_MS);
                    if let Ok(mut rt) = state.proxy_runtime.lock() {
                        rt.cooldowns_mut()
                            .park(&model.source, url, cooldown_ms, now_ms());
                    }
                    continue;
                }
                return Ok(reply);
            }
            Err(err) => {
                let proxy_err = err.message.contains("proxy")
                    || err.message.contains("Proxy")
                    || err.message.contains("tunnel")
                    || err.message.contains("connect");
                if is_assigned
                    && proxy_err
                    && step + 1 < MAX_PROXY_STEPS
                    && let proxy::ProxyPlan::Assigned { url, .. } = &plan
                {
                    refused.insert(url.clone());
                    if let Ok(mut rt) = state.proxy_runtime.lock() {
                        rt.cooldowns_mut().park(
                            &model.source,
                            url,
                            proxy::DEFAULT_COOLDOWN_MS,
                            now_ms(),
                        );
                    }
                    last_error = Some(err);
                    continue;
                }
                return Err(err);
            }
        }
    }
    Err(last_error
        .unwrap_or_else(|| forward_error(502, "all assigned proxies refused".to_string())))
}

#[allow(clippy::result_large_err)] // error carries fusion leg activity
async fn send_once_with_plan(
    state: &std::sync::Arc<AppState>,
    caller_headers: &CallerHeaders,
    model: &ModelDef,
    parsed: router_translator::value::Value,
    plan: &proxy::ProxyPlan,
) -> Result<UpstreamReply, ForwardError> {
    if let proxy::ProxyPlan::Fail(msg) = plan {
        return Err(forward_error(502, format!("strict proxy: {msg}")));
    }
    if model.source == "kilo" {
        // Stable per-conversation task id: caller's session header
        // when present, else the persisted Kilo identity task.
        let task_id = ["x-session-id", "x-opencode-session", "x-kilocode-taskid"]
            .iter()
            .find_map(|name| {
                caller_headers
                    .get(*name)
                    .and_then(|v| v.to_str().ok())
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_default();
        return kilo_chat(state, model, parsed.clone(), &task_id, plan).await;
    }

    let caller: BTreeMap<String, Vec<String>> = caller_headers
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|v| (k.as_str().to_string(), vec![v.to_string()]))
        })
        .collect();
    // Identity snapshot under the lock; execution runs
    // outside it (parallel panel legs), rotation re-locks
    // and CASes on this generation.
    let (headers, generation) = {
        let mut store = state.store.lock().await;
        match store.opencode_headers(Some(&caller), false, now_ms()) {
            Ok(headers) => (headers, store.generation),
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

    let attempt_plan_val = attempt_plan(
        &parsed,
        &model.id,
        &model.wire_api,
        model.max_tokens,
        model.reasoning,
        &session,
    );
    let url = if attempt_plan_val.responses_wire {
        format!("{ZEN_INFERENCE_URL}/responses")
    } else {
        format!("{ZEN_INFERENCE_URL}/chat/completions")
    };
    let client =
        match state
            .proxy_clients
            .get_or_build(plan, true, std::time::Duration::from_secs(10))
        {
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
    let rotate_state = state.clone();
    let generation_cell = std::sync::Arc::new(Mutex::new(generation));
    let rotate = move |prev: BTreeMap<String, Vec<String>>| {
        let state = rotate_state.clone();
        let generation_cell = generation_cell.clone();
        async move {
            let expected = generation_cell.lock().map_or(0, |g| *g);
            let mut store = state.store.lock().await;
            let (headers, _variant, current) = store.rotate_cas(&prev, expected, now_ms())?;
            if let Ok(mut guard) = generation_cell.lock() {
                *guard = current;
            }
            Ok(headers)
        }
    };
    let outcome = execute_zen(
        &url,
        &attempt_plan_val,
        &model.wire_api,
        headers,
        free_auth,
        rotation_disabled,
        rotate,
        send,
    )
    .await;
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
                responses_wire: attempt_plan_val.responses_wire,
                extra_activity: Vec::new(),
            })
        }
        Err(e) => Err(forward_error(502, format!("upstream request failed: {e}"))),
    }
}

#[allow(clippy::result_large_err)] // error carries fusion leg activity
async fn kilo_chat(
    state: &std::sync::Arc<AppState>,
    model: &ModelDef,
    parsed: router_translator::value::Value,
    caller_task_id: &str,
    plan: &proxy::ProxyPlan,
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
    let identity = KiloIdentity::load_or_create(&state.data_dir);
    let task_id = if caller_task_id.is_empty() {
        identity.task_id.as_str()
    } else {
        caller_task_id
    };
    let mut headers = state
        .kilo_config
        .headers_with_identity(task_id, &identity.machine_id);
    headers.insert("content-type".to_string(), "application/json".to_string());
    headers.insert("accept".to_string(), "*/*".to_string());
    // Operator header overrides apply to the Kilo lane only.
    // The Zen lane must NOT apply them: its exact Bun
    // identity/fingerprint is the lane's whole mechanism.
    for (name, value) in dashboard_stub::override_headers(&fresh_raw(state), "kilocode") {
        if let Some(value) = value.as_str() {
            headers.insert(name.to_ascii_lowercase(), value.to_string());
        }
    }
    let client =
        match state
            .proxy_clients
            .get_or_build(plan, false, std::time::Duration::from_secs(10))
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
                        extra_activity: Vec::new(),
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
    openai_completion_to_anthropic_message_priced, parse_anthropic_request,
};
use router_translator::caller_tools::CallerTools;
use router_translator::responses::render_response;
use router_translator::responses::to_chat_response;
use router_translator::responses_endpoint::{
    err_body, responses_turn_to_chat_body, sse_error_message,
};
use router_translator::stream::{
    AnthropicEncoder, ChatStreamDecoder, ChatToolCallFilter, PendingJson, PendingJsonRejoiner,
    ResponsesEncoder, SseFrameSplitter, frame_data,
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

/// Caller-tools bridging/filtering is bansos Zen-gate logic:
/// scoped to Zen attempts only (T0). Kilo replies keep their
/// tool calls untouched.
fn zen_caller_tools(reply: &UpstreamReply, request: &TtValue) -> Option<CallerTools> {
    if reply.source == "zen" {
        CallerTools::from_body(request)
    } else {
        None
    }
}

/// Fold tool handling: Zen bridges/filters onto caller tools;
/// Kilo (non-Zen) passes calls through verbatim. Distinct from
/// `None` caller tools, which on Zen drops injected calls.
#[derive(Clone, Copy)]
enum FoldTools<'a> {
    Zen(Option<&'a CallerTools>),
    Passthrough,
}

fn fold_tools<'a>(reply: &UpstreamReply, tools: Option<&'a CallerTools>) -> FoldTools<'a> {
    if reply.source == "zen" {
        FoldTools::Zen(tools)
    } else {
        FoldTools::Passthrough
    }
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
fn fold_chat_sse(body: &[u8], model_id: &str, tools: FoldTools<'_>) -> Result<TtValue, String> {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut finish = "stop".to_string();
    let mut usage: Option<TtValue> = None;
    let mut stream_err = String::new();
    let mut calls: std::collections::BTreeMap<i64, FoldCall> = std::collections::BTreeMap::new();
    let mut rejoiner = PendingJsonRejoiner::new();
    for frame in split_frames(body) {
        let Some(data) = frame_data(&frame) else {
            continue;
        };
        if data == "[DONE]" {
            break;
        }
        // Split-JSON rejoin (Go pendingJSON); held/dropped frames
        // emit nothing, dropped carries its named reason in the
        // translator variant.
        let PendingJson::Complete(data) = rejoiner.push(&data) else {
            continue;
        };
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
            FoldTools::Passthrough => Some(router_translator::caller_tools::TranslatedCall {
                name: call.name.clone(),
                arguments: args,
            }),
            FoldTools::Zen(Some(tools)) if tools.has(&call.name) => {
                Some(tools.own_args(&call.name, &args).unwrap_or(
                    router_translator::caller_tools::TranslatedCall {
                        name: call.name.clone(),
                        arguments: args,
                    },
                ))
            }
            FoldTools::Zen(Some(tools)) => tools.bridge(&call.name, &args, &id),
            FoldTools::Zen(None) => None,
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
    if stream_requested && is_event_stream(content_type.as_deref()) && reply.source == "zen" {
        let filtered = filter_chat_sse(&body, request);
        return (reply.status, content_type, filtered);
    }
    if !stream_requested && looks_like_sse(&body, content_type.as_deref()) {
        // The Zen transform forces upstream streaming; fold the
        // chunks back into one completion for a non-stream caller.
        let tools = zen_caller_tools(&reply, request);
        return match fold_chat_sse(&body, &reply.model_id, fold_tools(&reply, tools.as_ref())) {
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
    prompt_estimate: i64,
    seed: &router_core::pricing::PricingSeed,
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
            let tools = zen_caller_tools(reply, chat_body);
            fold_chat_sse(&body, &reply.model_id, fold_tools(reply, tools.as_ref()))
                .map_err(|message| (502, message))?
        } else {
            TtValue::parse_bytes(&body)
                .map_err(|_| (502, "invalid upstream response".to_string()))?
        };
        let message = openai_completion_to_anthropic_message_priced(&parsed, seed);
        return Ok((
            "application/json".to_string(),
            message.to_json_string().into_bytes(),
        ));
    }
    let tools = zen_caller_tools(reply, chat_body);
    let mut encoder = AnthropicEncoder::new(&reply.model_id, tools);
    encoder.set_prompt_estimate(prompt_estimate);
    encoder.set_pricing_seed(seed.clone());
    let mut out = String::new();
    let mut started = false;
    let mut failed: Option<String> = None;
    let mut rejoiner = PendingJsonRejoiner::new();
    for frame in split_frames(&body) {
        let Some(data) = frame_data(&frame) else {
            continue;
        };
        if data == "[DONE]" {
            break;
        }
        let PendingJson::Complete(data) = rejoiner.push(&data) else {
            continue;
        };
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
    req: HttpRequest,
    State(state): State,
    caller_headers: CallerHeaders,
    body: String,
) -> Response {
    let started = std::time::Instant::now();
    let identity = match authenticate(&state, &req, AuthLane::Anthropic, body_stream_flag(&body)) {
        Ok(identity) => identity,
        Err(refusal) => return *refusal,
    };
    let body = match guardrails_apply(&state, identity.as_ref(), body) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    // Go seeds (len(body)+3)/4 as the terminal-usage input
    // fallback (chat_messages.go @82f140b).
    let prompt_estimate = i64::try_from(body.len().div_ceil(4)).unwrap_or(0);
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
    let reply = match forward_chat(
        &state,
        &caller_headers,
        &chat_body,
        "anthropic",
        started,
        identity.as_ref(),
    )
    .await
    {
        Ok(reply) => reply,
        Err(e) if e.guardrail_blocked => return guardrails_outbound_block_response(),
        Err(e) => {
            let status = u16::try_from(e.status).unwrap_or(502);
            return anthropic_error_response(status, &e.message);
        }
    };
    let status = reply.status;
    let seed = pricing_seed(&state, &reply.source, &reply.model_id);
    let transformed = tokio::task::spawn_blocking(move || {
        transform_anthropic_reply(&reply, &chat_body, stream, prompt_estimate, &seed)
    })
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
    custom_tool_names: &[String],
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
            let tools = zen_caller_tools(reply, chat_body);
            fold_chat_sse(&body, &reply.model_id, fold_tools(reply, tools.as_ref()))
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
    let tools = zen_caller_tools(reply, chat_body);
    let mut encoder = ResponsesEncoder::new(&reply.model_id, tools);
    // Go CustomToolNames threading: names collected at request
    // lowering mark the stream encoder (all lanes; caller-tools
    // bridging above stays Zen-scoped). Non-stream render keeps
    // Go parity: ChatResponseToResponses receives no names there.
    encoder.set_custom_tool_names(custom_tool_names);
    let mut out = String::new();
    let mut failed: Option<String> = None;
    let mut rejoiner = PendingJsonRejoiner::new();
    for frame in split_frames(&body) {
        let Some(data) = frame_data(&frame) else {
            continue;
        };
        if data == "[DONE]" {
            continue;
        }
        let PendingJson::Complete(data) = rejoiner.push(&data) else {
            continue;
        };
        let Ok(chunk) = TtValue::parse(&data) else {
            continue;
        };
        let message = sse_error_message(&chunk);
        if !message.is_empty() {
            failed = Some(message);
            break;
        }
        for frame in encoder.push(&chunk) {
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
    req: HttpRequest,
    State(state): State,
    caller_headers: CallerHeaders,
    body: String,
) -> Response {
    let started = std::time::Instant::now();
    let identity = match authenticate(&state, &req, AuthLane::Responses, body_stream_flag(&body)) {
        Ok(identity) => identity,
        Err(refusal) => return *refusal,
    };
    let body = match guardrails_apply(&state, identity.as_ref(), body) {
        Ok(body) => body,
        Err(response) => return *response,
    };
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
    let custom_tool_names: Vec<String> = match turn.get("customToolNames") {
        Some(TtValue::Array(names)) => names
            .iter()
            .filter_map(|name| name.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    };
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
    let reply = match forward_chat(
        &state,
        &caller_headers,
        &chat_body,
        "responses",
        started,
        identity.as_ref(),
    )
    .await
    {
        Ok(reply) => reply,
        Err(e) if e.guardrail_blocked => return guardrails_outbound_block_response(),
        Err(e) => return responses_forward_error(e.status, &e.message),
    };
    let status = reply.status;
    let transformed = tokio::task::spawn_blocking(move || {
        transform_responses_reply(&reply, &chat_body, stream, &custom_tool_names)
    })
    .await;
    match transformed {
        Ok(Ok((content_type, body))) => reply_response(status, Some(&content_type), body),
        Ok(Err((status, message))) => responses_forward_error(i64::from(status), &message),
        Err(_) => responses_err_body(500, "translation failed"),
    }
}

/// Serve until the process is stopped (blocking; owns the
/// actix runtime). Two workers: this is a phone gateway, and
/// handlers are async + `spawn_blocking` for CPU work, so a
/// worker per core would only multiply thread stacks; two
/// keeps a slow handler from head-of-line blocking the rest.
/// Shared state is one `Arc` cloned into both workers.
/// Shutdown timeout 2s so `9router-rs stop` (SIGTERM, 3s
/// wait) reports stopped even with SSE streams open.
///
/// # Errors
/// Returns the bind/serve IO error.
pub fn serve(config: &Config) -> Result<(), router_core::Error> {
    // Bind revisit (1a-iii): re-evaluated from the auth +
    // keys stores here in the serving process, so the
    // `start --bg` child can never inherit a stale verdict.
    auth::bind_verdict(&config.data_dir, config.bind.ip()).map_err(router_core::Error::Config)?;
    if !keys::is_loopback(config.bind.ip()) {
        tracing::warn!("{}", auth::PLAIN_HTTP_WARNING);
    }
    health::start_stall_recorder();
    let state = build_state(config);
    let bind = config.bind;
    let sync_state = state.clone();
    actix_web::rt::System::new().block_on(async move {
        // models.dev pricing sync, off the request path: first
        // pass 30s after boot (promptly for a pre-schema
        // cache heal), then 24h (Go cadence). The
        // kill-switch stops the refresh only; a seeded cache
        // still loads and prices.
        if catalog_sync::sync_disabled() {
            tracing::info!("pricing catalog sync off (ROUTER_CATALOG_SYNC=off)");
        } else {
            tokio::spawn(async move {
                tokio::time::sleep(catalog_sync::first_sync_delay(&sync_state.synced)).await;
                loop {
                    if let Err(error) =
                        catalog_sync::sync_once(&sync_state.synced, &sync_state.data_dir).await
                    {
                        tracing::warn!(%error, "pricing catalog sync failed");
                    }
                    tokio::time::sleep(catalog_sync::SYNC_INTERVAL).await;
                }
            });
        }
        let server = HttpServer::new(move || {
            App::new()
                .app_data(web::Data::new(state.clone()))
                .wrap(actix_web::middleware::from_fn(trace))
                .configure(routes)
        })
        .workers(2)
        .shutdown_timeout(2)
        .bind(bind)?;
        tracing::info!(%bind, "9router-rs listening");
        server.run().await?;
        Ok::<(), std::io::Error>(())
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One in-process request through the actix app (fresh
    /// state per call, like the pre-migration oneshot tests).
    async fn call(
        config: &Config,
        method: &str,
        uri: &str,
        body: Option<&str>,
    ) -> (StatusCode, String) {
        let app = actix_web::test::init_service(
            App::new()
                .app_data(web::Data::new(build_state(config)))
                .configure(routes),
        )
        .await;
        // The harness models the loopback dashboard caller
        // (keys routes are loopback-only pre-login).
        let mut request = actix_web::test::TestRequest::default()
            .method(actix_web::http::Method::from_bytes(method.as_bytes()).expect("method"))
            .uri(uri)
            .peer_addr("127.0.0.1:12345".parse().expect("peer"))
            .insert_header(("host", "127.0.0.1:20128"));
        if let Some(body) = body {
            request = request.set_payload(body.to_string());
        }
        let response = actix_web::test::call_service(&app, request.to_request()).await;
        let status = response.status();
        let bytes = actix_web::test::read_body(response).await;
        (
            status,
            String::from_utf8(bytes.to_vec()).expect("utf8 body"),
        )
    }

    #[test]
    fn combo_exec_cfg_and_disabled_and_legs() {
        let raw: serde_json::Map<String, Value> = serde_json::from_value(json!({
            "comboStrategies": {"panel": {
                "strategy": "fusion", "judgeModel": "oc/judge-free",
                "smartPolicy": "Strict", "sessionSticky": false,
                "confidenceThreshold": 0.7, "routerModel": "oc/router-free"
            }},
            "comboMeta": {"panel": {
                "customPrompt": "be terse", "fallbackStatusCodes": [400, 429]
            }},
            "disabledModels": {"oc": ["gone-free"], "kilocode": ["kc/dead-free"]}
        }))
        .expect("raw map");
        let cfg = parse_combo_exec_cfg(&raw, "panel");
        assert_eq!(cfg.judge_model, "oc/judge-free");
        assert_eq!(cfg.smart_policy, "strict");
        assert_eq!(cfg.session_sticky, Some(false));
        assert_eq!(cfg.confidence_threshold, Some(0.7));
        assert_eq!(cfg.router_model, "oc/router-free");
        assert_eq!(cfg.custom_prompt, "be terse");
        assert_eq!(cfg.fallback_codes, Some(vec![400, 429]));
        let zen = ModelDef {
            id: "gone-free".to_string(),
            source: "zen".to_string(),
            ..ModelDef::default()
        };
        let kilo = ModelDef {
            id: "dead-free".to_string(),
            source: "kilo".to_string(),
            ..ModelDef::default()
        };
        assert!(model_disabled(&raw, &zen));
        assert!(model_disabled(&raw, &kilo));
        assert!(failover::strategy_honoured("fusion"));
        assert!(failover::strategy_honoured("smart"));
        let leg = ActivityLeg {
            model: "a-free".to_string(),
            upstream: "zen".to_string(),
            input_tokens: 1,
            output_tokens: 2,
            cached_tokens: 0,
            cost: 0.0,
            duration_ms: 3,
            status: "ok".to_string(),
            status_code: None,
        };
        let attached = attach_legs(Err(forward_error(503, "x".to_string())), vec![leg]);
        assert!(matches!(attached, Err(error) if error.extra_activity.len() == 1));
    }

    /// Identity-lock refactor fixture (Pax blocker): two Zen
    /// legs execute truly in parallel (barrier in fake send;
    /// a store lock held across HTTP would deadlock into the
    /// timeout), both 429, and CAS rotation mints exactly
    /// once — the stale leg adopts the newer identity, no
    /// rotation or burned session is lost.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // concurrent fixture
    async fn parallel_zen_legs_cas_rotation() {
        let dir = std::env::temp_dir().join(format!("zen-cas-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let store =
            std::sync::Arc::new(tokio::sync::Mutex::new(ZenIdentityStore::new(dir.clone())));
        let (headers, generation) = {
            let mut guard = store.lock().await;
            guard.ua_env = String::new();
            guard.rotation_env = String::new();
            let headers = guard
                .opencode_headers(None, false, now_ms())
                .expect("headers");
            let headers: BTreeMap<String, String> = headers
                .into_iter()
                .map(|(k, v)| (k.to_lowercase(), v))
                .collect();
            (headers, guard.generation)
        };
        let burned = headers["x-opencode-session"].clone();
        let body =
            parse_request_body(r#"{"model":"x","messages":[{"role":"user","content":"hi"}]}"#)
                .expect("parse");
        let plan = attempt_plan(&body, "big-pickle", "chat", 0, false, &burned);
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let leg = |store: std::sync::Arc<tokio::sync::Mutex<ZenIdentityStore>>,
                   barrier: std::sync::Arc<tokio::sync::Barrier>,
                   plan: router_providers::zen_executor::AttemptPlan,
                   headers: BTreeMap<String, String>| async move {
            let generation_cell = std::sync::Arc::new(Mutex::new(generation));
            let rotate = move |prev: BTreeMap<String, Vec<String>>| {
                let store = store.clone();
                let generation_cell = generation_cell.clone();
                async move {
                    let expected = generation_cell.lock().map_or(0, |g| *g);
                    let mut guard = store.lock().await;
                    let (headers, _variant, current) =
                        guard.rotate_cas(&prev, expected, now_ms())?;
                    if let Ok(mut cell) = generation_cell.lock() {
                        *cell = current;
                    }
                    Ok(headers)
                }
            };
            let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let send =
                move |_url: String, _headers: BTreeMap<String, String>, _payload: Vec<u8>| {
                    let barrier = barrier.clone();
                    let calls = calls.clone();
                    async move {
                        let n = calls.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            // Both legs must be in flight together.
                            barrier.wait().await;
                            Ok((429, BTreeMap::new(), b"rate limited".to_vec()))
                        } else {
                            Ok((
                                200,
                                BTreeMap::from([(
                                    "content-type".to_string(),
                                    "application/json".to_string(),
                                )]),
                                br#"{"choices":[{"message":{"content":"ok"}}]}"#.to_vec(),
                            ))
                        }
                    }
                };
            execute_zen(
                "https://example.invalid/chat",
                &plan,
                "chat",
                headers,
                true,
                false,
                rotate,
                send,
            )
            .await
        };
        let both = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            futures_join(
                leg(
                    store.clone(),
                    barrier.clone(),
                    plan.clone(),
                    headers.clone(),
                ),
                leg(store.clone(), barrier, plan, headers),
            ),
        )
        .await
        .expect("parallel legs must not serialize on the store lock");
        assert_eq!(both.0.expect("leg a").status, 200);
        assert_eq!(both.1.expect("leg b").status, 200);
        let guard = store.lock().await;
        assert_eq!(guard.rotation_count, 1, "exactly one mint");
        assert_eq!(guard.burned, burned, "burned session preserved");
        assert_ne!(
            guard.cached.as_ref().map(|i| i.session.clone()),
            Some(burned),
            "adopted identity is the rotated one"
        );
        drop(guard);
        let _ = std::fs::remove_dir_all(dir);
    }

    async fn futures_join<A, B>(
        a: impl std::future::Future<Output = A>,
        b: impl std::future::Future<Output = B>,
    ) -> (A, B) {
        tokio::join!(a, b)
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
        let (status, text) = call(&config, "GET", "/api/providers", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains(r#""name":"fast""#), "{text}");
        assert!(text.contains(r#""maxRetries":5"#), "{text}");
        assert!(text.contains(r#""kiloApiKeySet":true"#), "{text}");
        assert!(!text.contains("secret-key"), "{text}");
    }

    #[tokio::test]
    async fn health_ok_and_bansos_routes_removed() {
        let dir = std::env::temp_dir().join(format!("dashboard-reads-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let config = Config {
            data_dir: dir.clone(),
            ..Config::default()
        };
        // 9router-go HealthBody shape (bansos handleHealth
        // payload removed 2026-12-22, Jayden source rule).
        let (status, text) = call(&config, "GET", "/health", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains(r#""status":"ok""#), "{text}");
        assert!(text.contains(r#""stall""#), "{text}");
        assert!(!text.contains("catalogReady"), "{text}");
        let (status, text) = call(&config, "GET", "/api/health", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains(r#""stall""#), "{text}");
        let (status, _) = call(&config, "OPTIONS", "/health", None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        // /healthz dropped 2026-12-22 (neither 9router-go nor
        // bansos; Jayden: drop everything not reliable to 9router).
        let (status, _) = call(&config, "GET", "/healthz", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(&config, "POST", "/health", None).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        // Removed with the actix migration (dashboard uses
        // /api/* only): every /bansos-go/* read now 404s.
        for uri in [
            "/bansos-go/status",
            "/bansos-go/usage?window=today",
            "/bansos-go/events?limit=5",
            "/bansos-go/config",
            "/bansos-go/logs?lines=1",
            "/bansos-go/doctor",
            "/bansos-go/relay",
        ] {
            let (status, _) = call(&config, "GET", uri, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        }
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
            extra_activity: Vec::new(),
        }
    }

    #[test]
    fn pricing_overlay_parse_keeps_valid_rows() {
        let raw = serde_json::json!({
            "userModelPricing": {
                "zen": {"paid-model": {"input": 2, "output": 4, "cached": 0.2}},
                "opencode": {"bad-row": {"input": -1, "output": 4},
                             "text-row": {"input": "2"},
                             "zero-row": {"input": 0, "output": 0}},
                "broken": 42
            }
        });
        let map = raw.as_object().expect("object").clone();
        let overlay = pricing_overlay_from_raw(&map);
        // Lane spelling canonicalizes; valid row prices.
        let priced = router_core::pricing::get_pricing(
            "oc",
            "paid-model",
            &overlay,
            &router_core::pricing::SyncedPricing::empty(),
        )
        .expect("overlay row");
        assert!((priced.input_per_1m - 2.0).abs() < 1e-12);
        // Negative/text/zero rows dropped, not fatal.
        assert!(
            router_core::pricing::get_pricing(
                "opencode",
                "bad-row",
                &overlay,
                &router_core::pricing::SyncedPricing::empty()
            )
            .is_none()
        );
        assert!(
            router_core::pricing::get_pricing(
                "opencode",
                "text-row",
                &overlay,
                &router_core::pricing::SyncedPricing::empty()
            )
            .is_none()
        );
        assert!(
            router_core::pricing::get_pricing(
                "opencode",
                "zero-row",
                &overlay,
                &router_core::pricing::SyncedPricing::empty()
            )
            .is_none()
        );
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
    fn probe_verdict_reads_folded_sse_reply() {
        // Device probe 2026-12-22: Zen forces SSE upstream
        // for stream:false; judging the raw body read a
        // healthy model as "HTTP 200: empty reply".
        let request = TtValue::parse(r#"{"model":"big-pickle","stream":false}"#).expect("parse");
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let (status, _, body) =
            transform_chat_reply(reply(200, "text/event-stream", sse, false), &request);
        let verdict = probe_verdict(status, &body, 12);
        assert_eq!(verdict["ok"], json!(true), "{verdict}");
        assert_eq!(verdict["status"], json!(200));
        // Reasoning-only length-limited fold passes with note.
        let sse = "data: {\"choices\":[{\"delta\":{\"reasoning\":\"thinking\"},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n\n";
        let (status, _, body) =
            transform_chat_reply(reply(200, "text/event-stream", sse, false), &request);
        let verdict = probe_verdict(status, &body, 12);
        assert_eq!(verdict["ok"], json!(true), "{verdict}");
        assert_eq!(
            verdict["note"],
            json!("reasoning-only response (length-limited)")
        );
    }

    #[test]
    fn probe_verdict_failure_shapes() {
        let empty = probe_verdict(200, b"", 5);
        assert_eq!(empty["ok"], json!(false));
        assert_eq!(
            empty["error"],
            json!("Provider returned no completion choices for this model")
        );
        let envelope = probe_verdict(200, br#"{"error":{"message":"quota exhausted"}}"#, 5);
        assert_eq!(envelope["error"], json!("quota exhausted"));
        let http = probe_verdict(429, br#"{"error":{"message":"slow down"}}"#, 5);
        assert_eq!(http["error"], json!("HTTP 429: slow down"));
        assert_eq!(http["status"], json!(429));
        let content = probe_verdict(
            200,
            br#"{"choices":[{"message":{"content":"hi"},"finish_reason":"stop"}]}"#,
            5,
        );
        assert_eq!(content["ok"], json!(true));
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
    fn streamed_kilo_reply_keeps_tool_calls() {
        // T0: caller-tools filter is Zen-gate logic only.
        let request = TtValue::parse(r#"{"model":"kilo-auto/free","stream":true}"#).expect("parse");
        let body = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"shell\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n";
        let mut kilo = reply(200, "text/event-stream", body, false);
        kilo.source = "kilo".to_string();
        let (_, _, body) = transform_chat_reply(kilo, &request);
        let text = String::from_utf8(body).expect("utf8");
        assert!(text.contains("shell"), "{text}");
    }

    #[test]
    fn folded_kilo_reply_keeps_tool_calls() {
        // TR0 fold regression guard: Kilo non-stream SSE fold
        // passes calls verbatim (None caller-tools on Zen drops).
        let request = TtValue::parse(r#"{"model":"kilo-auto/free"}"#).expect("parse");
        let body = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"shell\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n";
        let mut kilo = reply(200, "text/event-stream", body, false);
        kilo.source = "kilo".to_string();
        let (_, _, body) = transform_chat_reply(kilo, &request);
        let text = String::from_utf8(body).expect("utf8");
        assert!(text.contains("shell"), "{text}");
        assert!(text.contains("tool_calls"), "{text}");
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
            0,
            &router_core::pricing::PricingSeed::default(),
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
            0,
            &router_core::pricing::PricingSeed::default(),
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
            &[],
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
            &[],
        )
        .expect("transform stream");
        assert_eq!(content_type, "text/event-stream");
        let text = String::from_utf8(body).expect("utf8");
        assert!(text.contains("response.created"), "{text}");
        assert!(text.contains("hi"), "{text}");
        assert!(text.contains("response.completed"), "{text}");

        // CustomToolNames threading: a declared custom tool's
        // call replays as custom_tool_call_input, not arguments.
        let chunk = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"exec\",\"arguments\":\"{\\\"input\\\":\\\"ls\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n";
        let (_, body) = transform_responses_reply(
            &reply(200, "text/event-stream", chunk, false),
            &chat_body,
            true,
            &["exec".to_string()],
        )
        .expect("transform custom stream");
        let text = String::from_utf8(body).expect("utf8");
        assert!(
            text.contains("response.custom_tool_call_input.done"),
            "{text}"
        );
        assert!(text.contains(r#""type":"custom_tool_call""#), "{text}");
        assert!(text.contains(r#""input":"ls""#), "{text}");
        assert!(!text.contains("function_call_arguments"), "{text}");
    }

    #[tokio::test]
    async fn responses_rejects_bad_body() {
        for (body, needle) in [
            ("not json", "invalid JSON body"),
            (r#"{"input":"hi"}"#, "missing required field: model"),
            (r#"{"model":"m"}"#, "missing required field: input"),
        ] {
            let (status, text) =
                call(&Config::default(), "POST", "/v1/responses", Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(text.contains(needle), "{text}");
            assert!(text.contains(r#"{"error":{"message":"#), "{text}");
        }
    }

    #[tokio::test]
    async fn messages_rejects_bad_body() {
        let (status, text) = call(
            &Config::default(),
            "POST",
            "/v1/messages",
            Some(r#"{"model":"m"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(text.contains("missing required field: messages"), "{text}");
        assert!(text.contains("invalid_request_error"), "{text}");
    }

    #[tokio::test]
    async fn caveman_levels_round_trip_put_restart() {
        // Device nit c8aabd9: PUT cavemanLevel=full after
        // wenyan-ultra, restart read wenyan-ultra back. Every
        // level must survive PUT -> persist -> reload (the
        // restart read), with inputMode flipping alongside.
        let dir = std::env::temp_dir().join(format!("caveman-level-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let seed = br#"{"cavemanEnabled":true,"cavemanLevel":"wenyan-ultra"}"#;
        std::fs::write(dir.join("config.json"), seed).expect("seed writes");
        let (stored, invalid) = router_core::config_store::load_from_bytes(Some(seed));
        assert!(!invalid);
        let config = Config {
            data_dir: dir.clone(),
            stored,
            ..Config::default()
        };
        for (index, level) in [
            "wenyan-ultra",
            "full",
            "lite",
            "ultra",
            "wenyan-lite",
            "wenyan",
            "wenyan-full",
            "full",
        ]
        .iter()
        .enumerate()
        {
            let input_mode = index % 2 == 0;
            let body = json!({
                "cavemanEnabled": true,
                "cavemanLevel": level,
                "cavemanInputMode": input_mode,
            })
            .to_string();
            let (status, _) = call(&config, "PUT", "/api/settings", Some(&body)).await;
            assert_eq!(status, StatusCode::OK, "PUT {level}");
            // Restart read: reload the persisted file fresh.
            let persisted = std::fs::read(dir.join("config.json")).expect("persisted");
            let (reloaded, invalid) = router_core::config_store::load_from_bytes(Some(&persisted));
            assert!(!invalid, "reload {level}");
            assert_eq!(reloaded.plugins.caveman.level, *level, "level {level}");
            assert!(reloaded.plugins.caveman.enabled, "enabled {level}");
            let restarted = Config {
                data_dir: dir.clone(),
                stored: reloaded,
                ..Config::default()
            };
            let (status, text) = call(&restarted, "GET", "/api/settings", None).await;
            assert_eq!(status, StatusCode::OK);
            let view: Value = serde_json::from_str(&text).expect("settings json");
            assert_eq!(view["cavemanLevel"], json!(level), "view {level}");
            assert_eq!(
                view["cavemanInputMode"],
                json!(input_mode),
                "inputMode {level}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one boot-contract pass over every read
    async fn dashboard_api_reads() {
        async fn get(config: &Config, uri: &str) -> (StatusCode, Value) {
            let (status, text) = call(config, "GET", uri, None).await;
            (status, serde_json::from_str(&text).expect("json body"))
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

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one write->read sweep
    async fn stub_sweep_write_read_and_gaps() {
        let dir = std::env::temp_dir().join(format!("stub-sweep-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(
            dir.join("config.json"),
            r#"{"theme":"dark","kiloApiKey":"synthetic-secret","combos":[{"name":"fast","models":["big-pickle"]}]}"#,
        )
        .expect("seed config");
        let config = Config {
            data_dir: dir.clone(),
            ..Config::default()
        };
        let parse = |text: &str| serde_json::from_str::<Value>(text).expect("json body");

        // Connection toggle + reorder persist and read back.
        let (status, text) = call(
            &config,
            "PUT",
            "/api/connections/kilocode",
            Some(r#"{"isActive":false}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let (status, text) = call(
            &config,
            "POST",
            "/api/connections/kilocode/reorder",
            Some(r#"{"direction":"up"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(parse(&text)["connections"][0]["id"], json!("kilocode"));
        let (status, text) = call(&config, "GET", "/api/connections", None).await;
        assert_eq!(status, StatusCode::OK);
        let rows = parse(&text);
        assert_eq!(rows[0]["id"], json!("kilocode"));
        assert_eq!(rows[0]["isActive"], json!(0));
        assert_eq!(rows[0]["priority"], json!(1));

        // Overrides + caps round-trip; caps merge into the view.
        let (status, _) = call(
            &config,
            "PUT",
            "/api/providers/kilocode/overrides",
            Some(r#"{"headers":{"X-Custom":"1"}}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, text) = call(&config, "GET", "/api/providers/kc/overrides", None).await;
        assert_eq!(parse(&text)["headers"]["X-Custom"], json!("1"));
        let (status, text) = call(
            &config,
            "PUT",
            "/api/providers/opencode/models/big-pickle/caps",
            Some(r#"{"capsOverride":{"vision":true}}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(parse(&text)["detected"]["tools"], json!(true));
        let (_, text) = call(&config, "GET", "/api/models/caps?provider=opencode", None).await;
        assert_eq!(parse(&text)["caps"]["big-pickle"]["vision"], json!(true));

        // Notifications event -> read -> clear.
        let (status, text) = call(
            &config,
            "POST",
            "/api/notifications",
            Some(r#"{"action":"event","kind":"job","subject":"sync","title":"Done"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let (_, text) = call(&config, "GET", "/api/notifications?unread=1", None).await;
        assert_eq!(parse(&text)["unread"], json!(1));
        let (status, _) = call(
            &config,
            "POST",
            "/api/notifications",
            Some(r#"{"action":"read-all"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, text) = call(&config, "GET", "/api/notifications", None).await;
        assert_eq!(parse(&text)["unread"], json!(0));

        // Export carries no secret; import ignores key sections.
        let (status, text) = call(&config, "GET", "/api/settings/database", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!text.contains("synthetic-secret"), "{text}");
        assert_eq!(parse(&text)["settings"]["theme"], json!("dark"));
        let (status, text) = call(
            &config,
            "POST",
            "/api/settings/database?dryRun=1",
            Some(r#"{"settings":{"theme":"light"},"apiKeys":[{"key":"k"}]}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(parse(&text)["ignored"], json!(["apiKeys"]));
        let (_, text) = call(&config, "GET", "/api/settings", None).await;
        assert_eq!(
            parse(&text)["theme"],
            json!("dark"),
            "dry run must not persist"
        );

        // Database stats/prune-usage validation (no network).
        let (status, text) = call(&config, "GET", "/api/settings/database/stats", None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(parse(&text)["reclaimableBytes"], json!(0));
        let (status, text) = call(
            &config,
            "POST",
            "/api/settings/database/prune-usage?dryRun=1",
            Some(r#"{"days":30}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(parse(&text)["wouldDelete"], json!(0));
        let (status, _) = call(&config, "POST", "/api/settings/database/vacuum", Some("")).await;
        assert_eq!(status, StatusCode::OK);

        // Logo upload -> serve -> settings reflects it.
        let app = actix_web::test::init_service(
            App::new()
                .app_data(web::Data::new(build_state(&config)))
                .configure(routes),
        )
        .await;
        let request = actix_web::test::TestRequest::post()
            .uri("/api/settings/logo")
            .insert_header(("content-type", "multipart/form-data; boundary=abc"))
            .set_payload(
                "--abc\r\nContent-Disposition: form-data; name=\"file\"; filename=\"logo.png\"\r\n\r\nPNGDATA\r\n--abc--\r\n",
            )
            .to_request();
        let response = actix_web::test::call_service(&app, request).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (status, text) = call(&config, "GET", "/uploads/logo.png", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(text, "PNGDATA");
        let (_, text) = call(&config, "GET", "/api/settings", None).await;
        assert_eq!(parse(&text)["appLogoUrl"], json!("/uploads/logo.png"));

        // Shapes + named-gap refusals (no network).
        for (method, uri, body, want) in [
            ("GET", "/api/proxy-pools", None, StatusCode::OK),
            ("GET", "/api/tunnel/status", None, StatusCode::OK),
            ("GET", "/api/tunnel/tailscale-check", None, StatusCode::OK),
            ("GET", "/api/jailbreak/models/catalog", None, StatusCode::OK),
            ("GET", "/api/changelog", None, StatusCode::OK),
            (
                "POST",
                "/api/connections",
                Some("{}"),
                StatusCode::NOT_IMPLEMENTED,
            ),
            (
                "DELETE",
                "/api/connections/opencode",
                None,
                StatusCode::NOT_IMPLEMENTED,
            ),
            (
                "POST",
                "/api/provider-nodes",
                Some("{}"),
                StatusCode::NOT_IMPLEMENTED,
            ),
            (
                "POST",
                "/api/tunnel/enable",
                Some("{}"),
                StatusCode::NOT_IMPLEMENTED,
            ),
            (
                // Always-protected (1a-iii): session required
                // even login-off, so the 501 gap sits behind
                // the gate here.
                "POST",
                "/api/version/update",
                Some("{}"),
                StatusCode::UNAUTHORIZED,
            ),
            (
                "POST",
                "/api/models/test",
                Some(r#"{"model":"x","kind":"image"}"#),
                StatusCode::OK,
            ),
            (
                "POST",
                "/api/models/sync?provider=openai",
                Some(""),
                StatusCode::NOT_FOUND,
            ),
            (
                "POST",
                "/api/settings/currency/refresh",
                Some(r#"{"code":"ID","codes":["IDR"]}"#),
                StatusCode::BAD_REQUEST,
            ),
            (
                "POST",
                "/api/provider-nodes/validate",
                Some(r#"{"baseUrl":"http://169.254.169.254/","apiKey":"k"}"#),
                StatusCode::OK,
            ),
        ] {
            let (status, text) = call(&config, method, uri, body).await;
            assert_eq!(status, want, "{method} {uri}: {text}");
            assert!(!text.contains("synthetic-secret"), "{method} {uri}");
        }
        let (_, text) = call(&config, "GET", "/api/jailbreak/models/catalog", None).await;
        assert!(
            parse(&text)["models"]
                .as_array()
                .is_some_and(|models| models.iter().any(|m| m == "combo/fast")),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// 1a-ii route enumeration: every enforced engine route
    /// 401s without a key once one is stored (loopback peer —
    /// no exemption), health stays public, lane envelopes and
    /// Go messages are exact, query keys work only on stream
    /// turns, and a good key passes (models 200; chat-shaped
    /// lanes prove auth by reaching body validation, no
    /// upstream call).
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // route enumeration table
    async fn enforcement_route_enumeration() {
        let dir = std::env::temp_dir().join(format!("enforcement-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let config = Config {
            data_dir: dir.clone(),
            ..Config::default()
        };
        // No keys: models open (auth off).
        let (status, _) = call(&config, "GET", "/v1/models", None).await;
        assert_eq!(status, StatusCode::OK);
        // Seed one key directly in the store.
        let secret = format!("sk-{}", "ab".repeat(32));
        {
            let mut store = keys::KeyStore::open(&dir).expect("keys store");
            let created = keys::apply_op(
                &mut store,
                "create",
                "",
                r#"{"name":"Probe"}"#,
                "2026-12-23T00:00:00Z",
                &|| {
                    Ok((
                        "11111111-2222-4333-8444-555555555555".to_string(),
                        format!("sk-{}", "ab".repeat(32)),
                    ))
                },
            );
            assert_eq!(created.status, 200);
        }
        // Health public minimal, both spellings.
        for uri in ["/health", "/api/health"] {
            let (status, _) = call(&config, "GET", uri, None).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
        }
        // Every enforced route, no key: 401 + Go missing message.
        for (method, uri, body) in [
            ("GET", "/v1/models", None),
            (
                "POST",
                "/v1/chat/completions",
                Some(r#"{"model":"m","messages":[]}"#),
            ),
            (
                "POST",
                "/v1/messages",
                Some(r#"{"model":"m","messages":[]}"#),
            ),
            (
                "POST",
                "/v1/responses",
                Some(r#"{"model":"m","input":"hi"}"#),
            ),
            ("POST", "/responses", Some(r#"{"model":"m","input":"hi"}"#)),
        ] {
            let (status, text) = call(&config, method, uri, body).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}: {text}");
            assert!(text.contains("Authentication required."), "{uri}: {text}");
            assert!(!text.contains(&secret), "{uri}");
        }
        // Lane envelopes: messages is Anthropic-shaped,
        // responses carries param/retryable, chat/models OpenAI.
        let (_, text) = call(&config, "POST", "/v1/messages", Some("{}")).await;
        assert!(text.contains(r#""type":"error""#), "{text}");
        assert!(text.contains("authentication_error"), "{text}");
        let (_, text) = call(&config, "POST", "/v1/responses", Some("{}")).await;
        assert!(text.contains(r#""param":null"#), "{text}");
        assert!(text.contains("invalid_api_key"), "{text}");
        let (_, text) = call(&config, "GET", "/v1/models", None).await;
        assert!(text.contains("invalid_api_key"), "{text}");
        // Bad key: invalid, indistinguishable from rotated.
        let app = actix_web::test::init_service(
            App::new()
                .app_data(web::Data::new(build_state(&config)))
                .configure(routes),
        )
        .await;
        let request = actix_web::test::TestRequest::get()
            .uri("/v1/models")
            .peer_addr("127.0.0.1:12345".parse().expect("peer"))
            .insert_header(("authorization", "Bearer sk-wrong"))
            .to_request();
        let response = actix_web::test::call_service(&app, request).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let text =
            String::from_utf8(actix_web::test::read_body(response).await.to_vec()).expect("utf8");
        assert!(text.contains("Invalid API key."), "{text}");
        // x-goog-api-key rejected (missing, Go parity).
        let request = actix_web::test::TestRequest::get()
            .uri("/v1/models")
            .peer_addr("127.0.0.1:12345".parse().expect("peer"))
            .insert_header(("x-goog-api-key", secret.as_str()))
            .to_request();
        let response = actix_web::test::call_service(&app, request).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        // Good key: models 200 via Bearer and via X-API-Key.
        for (name, value) in [
            ("authorization", format!("Bearer {secret}")),
            ("x-api-key", secret.clone()),
        ] {
            let request = actix_web::test::TestRequest::get()
                .uri("/v1/models")
                .peer_addr("127.0.0.1:12345".parse().expect("peer"))
                .insert_header((name, value.as_str()))
                .to_request();
            let response = actix_web::test::call_service(&app, request).await;
            assert_eq!(response.status(), StatusCode::OK, "{name}");
        }
        // Non-stream query key rejected; stream query key
        // passes auth (400 body validation proves it, and the
        // secret is not echoed).
        let uri = format!("/v1/chat/completions?key={secret}");
        let (status, text) = call(
            &config,
            "POST",
            &uri,
            Some(r#"{"model":"m","messages":[],"stream":false}"#),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
        assert!(!text.contains(&secret), "{text}");
        let uri = format!("/v1/messages?key={secret}");
        let (status, text) = call(
            &config,
            "POST",
            &uri,
            Some(r#"{"model":"m","stream":true}"#),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(!text.contains(&secret), "{text}");
        let uri = format!("/v1/responses?apiKey={secret}");
        let (status, text) = call(
            &config,
            "POST",
            &uri,
            Some(r#"{"stream":true,"input":"hi"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        // Dashboard keys CRUD still loopback-guarded, client
        // key grants no dashboard access change (unchanged
        // until 1a-iii): list works from loopback harness.
        let (status, text) = call(&config, "GET", "/api/keys", None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(!text.contains(&secret), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Corrupt keys DB at boot: /v1 fails closed 503, health
    /// still answers, nothing opens.
    #[tokio::test]
    async fn corrupt_keys_db_fails_closed() {
        let dir = std::env::temp_dir().join(format!("enforcement-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("keys.sqlite3"), b"not a database").expect("seed corrupt");
        let config = Config {
            data_dir: dir.clone(),
            ..Config::default()
        };
        for (method, uri, body) in [
            ("GET", "/v1/models", None),
            ("POST", "/v1/chat/completions", Some("{}")),
            ("POST", "/v1/messages", Some("{}")),
            ("POST", "/v1/responses", Some("{}")),
            ("POST", "/responses", Some("{}")),
        ] {
            let (status, text) = call(&config, method, uri, body).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}: {text}");
            assert!(text.contains("fail-closed"), "{uri}: {text}");
        }
        let (status, _) = call(&config, "GET", "/health", None).await;
        assert_eq!(status, StatusCode::OK);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One request against a shared state (sessions/backoff
    /// persist across calls), returning status, body and
    /// the `Set-Cookie` header if any.
    #[allow(clippy::too_many_arguments)]
    async fn call_state(
        state: &std::sync::Arc<AppState>,
        method: &str,
        uri: &str,
        body: Option<&str>,
        cookie: Option<&str>,
        extra: &[(&str, &str)],
        peer: &str,
    ) -> (StatusCode, String, Option<String>) {
        let app = actix_web::test::init_service(
            App::new()
                .app_data(web::Data::new(state.clone()))
                .configure(routes),
        )
        .await;
        let mut request = actix_web::test::TestRequest::default()
            .method(actix_web::http::Method::from_bytes(method.as_bytes()).expect("method"))
            .uri(uri)
            .peer_addr(peer.parse().expect("peer"))
            .insert_header(("host", "127.0.0.1:20128"));
        if let Some(cookie) = cookie {
            request = request.insert_header(("cookie", cookie));
        }
        for (name, value) in extra {
            request = request.insert_header((*name, *value));
        }
        if let Some(body) = body {
            request = request.set_payload(body.to_string());
        }
        let response = actix_web::test::call_service(&app, request.to_request()).await;
        let status = response.status();
        let set_cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = actix_web::test::read_body(response).await;
        (
            status,
            String::from_utf8(bytes.to_vec()).expect("utf8 body"),
            set_cookie,
        )
    }

    #[allow(clippy::ref_option)] // test helper mirrors call sites
    fn cookie_pair(set_cookie: &Option<String>) -> String {
        let raw = set_cookie
            .as_ref()
            .map(String::as_str)
            .expect("set-cookie present");
        assert!(raw.contains("HttpOnly"), "{raw}");
        assert!(raw.contains("SameSite=Lax"), "{raw}");
        assert!(raw.contains("Path=/"), "{raw}");
        raw.split(';').next().expect("pair").to_string()
    }

    /// T1b RTK routes: real engine behind the dashboard
    /// gate. Auth-off and session-authorized callers get
    /// compression + the 68-filter catalog; login-on
    /// without a session (client key included) is gated
    /// like caveman/test; cross-origin POST is
    /// CSRF-refused; wrong methods are the router's 405;
    /// oversized payloads hit the route cap; the sample
    /// marker only ever appears in the authorized test
    /// response itself (never in refusals).
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // gate fixture table
    async fn rtk_routes_dashboard_gated_engine() {
        let lo = "127.0.0.1:12345";
        let parse = |text: &str| serde_json::from_str::<Value>(text).expect("json");
        let sample_text = format!(
            "On branch main\nChanges not staged for commit:\n  (use \"git add\" to update)\n\tmodified: RTK-SAMPLE-MARKER-7f3a.ts\n{}",
            "\tmodified: src/app.ts\n".repeat(40)
        );
        let sample = serde_json::json!({ "text": sample_text }).to_string();
        let assert_engine = |method: &str, status: StatusCode, text: &str| {
            assert_eq!(status, StatusCode::OK, "{method}: {text}");
            let view = parse(text);
            if method == "POST" {
                assert_eq!(view["matchedFilter"], json!("git-status"), "{text}");
                assert!(view["savedTokens"].as_u64().expect("saved") > 0, "{text}");
                assert!(
                    view["text"]
                        .as_str()
                        .expect("text")
                        .contains("RTK-SAMPLE-MARKER"),
                    "{text}"
                );
            } else {
                let filters = view["filters"].as_array().expect("filters");
                assert_eq!(filters.len(), 68, "{text}");
                assert!(
                    filters
                        .iter()
                        .any(|f| f["id"] == json!("git-status") && f["enabled"] == json!(true)),
                    "{text}"
                );
                assert!(!text.contains("RTK-SAMPLE-MARKER"), "{text}");
            }
        };

        // Login off (explicit skip): both routes answer,
        // slash spellings included; caveman/test too.
        let dir =
            std::env::temp_dir().join(format!("rtk-off-test-{}-{}", std::process::id(), now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let config = Config {
            data_dir: dir.clone(),
            ..Config::default()
        };
        let state = build_state(&config);
        let (status, text, _) = call_state(
            &state,
            "POST",
            "/api/setup",
            Some(r#"{"skipPassword":true}"#),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        for (method, uri, body) in [
            ("POST", "/api/tokensaver/rtk/test", Some(sample.as_str())),
            ("POST", "/api/tokensaver/rtk/test/", Some(sample.as_str())),
            ("GET", "/api/tokensaver/rtk/filters", None),
            ("GET", "/api/tokensaver/rtk/filters/", None),
        ] {
            let (status, text, _) = call_state(&state, method, uri, body, None, &[], lo).await;
            assert_engine(method, status, &text);
        }
        // Invalid JSON is Go's 400 envelope, sample absent.
        let (status, text, _) = call_state(
            &state,
            "POST",
            "/api/tokensaver/rtk/test",
            Some("RTK-SAMPLE-MARKER not json"),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(!text.contains("RTK-SAMPLE-MARKER"), "{text}");
        // Wrong methods: router 405.
        for (method, uri, body) in [
            ("GET", "/api/tokensaver/rtk/test", None),
            ("POST", "/api/tokensaver/rtk/filters", Some("{}")),
            ("DELETE", "/api/tokensaver/rtk/filters", None),
        ] {
            let (status, text, _) = call_state(&state, method, uri, body, None, &[], lo).await;
            assert_eq!(
                status,
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} {uri}: {text}"
            );
            assert!(!text.contains("RTK-SAMPLE-MARKER"), "{text}");
        }
        // Payload cap (route-table 2MiB + 256KiB).
        let oversized = "x".repeat(2 * 1024 * 1024 + 512 * 1024);
        let (status, text, _) = call_state(
            &state,
            "POST",
            "/api/tokensaver/rtk/test",
            Some(&oversized),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{text}");
        let _ = std::fs::remove_dir_all(&dir);

        // Login on: no session and client-key callers gated
        // (401 like caveman/test), cross-origin POST CSRF
        // 403, session caller reaches the engine.
        let dir =
            std::env::temp_dir().join(format!("rtk-on-test-{}-{}", std::process::id(), now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let config = Config {
            data_dir: dir.clone(),
            ..Config::default()
        };
        let state = build_state(&config);
        let (status, text, set_cookie) = call_state(
            &state,
            "POST",
            "/api/setup",
            Some(r#"{"password":"wizard-password-1"}"#),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let session = cookie_pair(&set_cookie);
        for (method, uri, body) in [
            ("POST", "/api/tokensaver/rtk/test", Some(sample.as_str())),
            ("GET", "/api/tokensaver/rtk/filters", None),
            (
                "POST",
                "/api/tokensaver/caveman/test",
                Some(sample.as_str()),
            ),
        ] {
            let (status, text, _) = call_state(&state, method, uri, body, None, &[], lo).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}: {text}");
            assert!(!text.contains("RTK-SAMPLE-MARKER"), "{text}");
        }
        // Client API key never grants the dashboard routes.
        let (status, text, _) = call_state(
            &state,
            "POST",
            "/api/keys",
            Some(r#"{"name":"rtk"}"#),
            Some(&session),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let secret = parse(&text)["key"].as_str().expect("secret").to_string();
        let bearer = format!("Bearer {secret}");
        for (method, uri, body) in [
            ("POST", "/api/tokensaver/rtk/test", Some(sample.as_str())),
            ("GET", "/api/tokensaver/rtk/filters", None),
        ] {
            let (status, text, _) = call_state(
                &state,
                method,
                uri,
                body,
                None,
                &[("authorization", &bearer)],
                lo,
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}: {text}");
            assert!(!text.contains("RTK-SAMPLE-MARKER"), "{text}");
            assert!(!text.contains(&secret), "{text}");
        }
        // CSRF: cross-origin POST refused even with session.
        let (status, text, _) = call_state(
            &state,
            "POST",
            "/api/tokensaver/rtk/test",
            Some(&sample),
            Some(&session),
            &[("origin", "http://evil.example")],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
        assert!(!text.contains("RTK-SAMPLE-MARKER"), "{text}");
        // Session-authorized: engine answers both routes.
        for (method, uri, body) in [
            ("POST", "/api/tokensaver/rtk/test", Some(sample.as_str())),
            ("GET", "/api/tokensaver/rtk/filters", None),
        ] {
            let (status, text, _) =
                call_state(&state, method, uri, body, Some(&session), &[], lo).await;
            assert_engine(method, status, &text);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 1a-iii gate enumeration: fresh wizard state, setup,
    /// session gate, client-key separation, CSRF, backoff,
    /// logout/change revocation, require-login toggle,
    /// always-protected + TOTP gap, no remote reset.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // gate enumeration
    async fn dashboard_auth_gate_enumeration() {
        let dir = std::env::temp_dir().join(format!(
            "auth-gate-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let config = Config {
            data_dir: dir.clone(),
            ..Config::default()
        };
        let state = build_state(&config);
        let lo = "127.0.0.1:12345";
        let parse = |text: &str| serde_json::from_str::<Value>(text).expect("json");

        // Fresh: wizard-eligible, login reported required,
        // not authenticated; dashboard API open loopback
        // until decided; always-protected already gated.
        let (status, text, _) =
            call_state(&state, "GET", "/api/auth/status", None, None, &[], lo).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let view = parse(&text);
        assert_eq!(view["requireLogin"], json!(true));
        assert_eq!(view["hasPassword"], json!(false));
        assert_eq!(view["authenticated"], json!(false));
        assert_eq!(view["initialPasswordSet"], json!(false));
        assert_eq!(view["requestIsLocal"], json!(true));
        let (status, text, _) = call_state(&state, "GET", "/api/setup", None, None, &[], lo).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse(&text)["status"], json!(true));
        let (status, _, _) = call_state(&state, "GET", "/api/settings", None, None, &[], lo).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) =
            call_state(&state, "GET", "/api/security/lockouts", None, None, &[], lo).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // No default password: 123456 never logs in.
        let (status, text, _) = call_state(
            &state,
            "POST",
            "/api/auth/login",
            Some(r#"{"password":"123456"}"#),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
        assert_eq!(parse(&text)["remainingBeforeLock"], json!(4));
        // Setup from a non-loopback peer is refused.
        let (status, _, _) = call_state(
            &state,
            "POST",
            "/api/setup",
            Some(r#"{"password":"wizard-password-1"}"#),
            None,
            &[],
            "192.168.1.50:12345",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // Cross-site setup is refused.
        let (status, _, _) = call_state(
            &state,
            "POST",
            "/api/setup",
            Some(r#"{"password":"wizard-password-1"}"#),
            None,
            &[("origin", "http://evil.example")],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // Short password refused; proper setup wins + cookie.
        let (status, _, _) = call_state(
            &state,
            "POST",
            "/api/setup",
            Some(r#"{"password":"short"}"#),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, text, set_cookie) = call_state(
            &state,
            "POST",
            "/api/setup",
            Some(r#"{"password":"wizard-password-1"}"#),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let session = cookie_pair(&set_cookie);
        // Second setup: already decided.
        let (status, _, _) = call_state(
            &state,
            "POST",
            "/api/setup",
            Some(r#"{"password":"wizard-password-2"}"#),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Gate on: no session 401, session 200, page 302.
        let (status, text, _) =
            call_state(&state, "GET", "/api/settings", None, None, &[], lo).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
        let (status, text, _) = call_state(
            &state,
            "GET",
            "/api/settings",
            None,
            Some(&session),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(parse(&text)["requireLogin"], json!(true));
        assert_eq!(parse(&text)["hasPassword"], json!(true));
        let (status, _, _) =
            call_state(&state, "GET", "/dashboard/keys", None, None, &[], lo).await;
        assert_eq!(status, StatusCode::FOUND);
        let (status, _, _) = call_state(&state, "GET", "/health", None, None, &[], lo).await;
        assert_eq!(status, StatusCode::OK);
        // Always-protected + TOTP gap behind the session.
        let (status, text, _) = call_state(
            &state,
            "GET",
            "/api/auth/totp",
            None,
            Some(&session),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(parse(&text)["enabled"], json!(false));
        let (status, text, _) = call_state(
            &state,
            "POST",
            "/api/auth/totp",
            Some(r#"{"action":"setup"}"#),
            Some(&session),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{text}");
        // No remote reset endpoint.
        let (status, _, _) = call_state(
            &state,
            "POST",
            "/api/auth/reset-password",
            Some("{}"),
            Some(&session),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // CSRF: cross-origin mutation with session refused.
        let (status, _, _) = call_state(
            &state,
            "POST",
            "/api/combos",
            Some(r#"{"name":"x","models":[]}"#),
            Some(&session),
            &[("origin", "http://evil.example")],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Client key never grants dashboard; session never /v1.
        let (status, text, _) = call_state(
            &state,
            "POST",
            "/api/keys",
            Some(r#"{"name":"gate"}"#),
            Some(&session),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let secret = parse(&text)["key"].as_str().expect("secret").to_string();
        let bearer = format!("Bearer {secret}");
        let (status, _, _) = call_state(
            &state,
            "GET",
            "/api/settings",
            None,
            None,
            &[("authorization", &bearer)],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _, _) =
            call_state(&state, "GET", "/v1/models", None, Some(&session), &[], lo).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _, _) = call_state(
            &state,
            "GET",
            "/v1/models",
            None,
            None,
            &[("authorization", &bearer)],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        // Keys CRUD from LAN peer with session + same-origin.
        let (status, _, _) = call_state(
            &state,
            "GET",
            "/api/keys",
            None,
            Some(&session),
            &[("origin", "http://127.0.0.1:20128")],
            "192.168.1.50:12345",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // Backoff: five 401s counting down, sixth 429, then
        // the correct password still works and clears.
        for remaining in [3, 2, 1, 0] {
            let (status, text, _) = call_state(
                &state,
                "POST",
                "/api/auth/login",
                Some(r#"{"password":"wrong-password"}"#),
                None,
                &[],
                lo,
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
            assert_eq!(parse(&text)["remainingBeforeLock"], json!(remaining));
            assert!(parse(&text).get("resetHint").is_none(), "{text}");
        }
        let (status, text, _) = call_state(
            &state,
            "POST",
            "/api/auth/login",
            Some(r#"{"password":"wrong-password"}"#),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{text}");
        assert!(
            parse(&text)["resetHint"]
                .as_str()
                .is_some_and(|hint| hint.contains("auth reset-password"))
        );
        // Lockouts list + unlock behind the session.
        let (status, text, _) = call_state(
            &state,
            "GET",
            "/api/security/lockouts",
            None,
            Some(&session),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(parse(&text)["lockouts"].as_array().map(Vec::len), Some(1));
        let (status, text, set_cookie) = call_state(
            &state,
            "POST",
            "/api/auth/login",
            Some(r#"{"password":"wizard-password-1"}"#),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let session2 = cookie_pair(&set_cookie);

        // Logout revokes immediately.
        let (status, _, _) = call_state(
            &state,
            "POST",
            "/api/auth/logout",
            Some("{}"),
            Some(&session2),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) = call_state(
            &state,
            "GET",
            "/api/settings",
            None,
            Some(&session2),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Password change: wrong current 401, right current
        // revokes the old session and re-issues the caller.
        let (status, _, _) = call_state(
            &state,
            "PUT",
            "/api/settings",
            Some(r#"{"currentPassword":"nope-nope","newPassword":"changed-password-2"}"#),
            Some(&session),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, text, set_cookie) = call_state(
            &state,
            "PUT",
            "/api/settings",
            Some(r#"{"currentPassword":"wizard-password-1","newPassword":"changed-password-2"}"#),
            Some(&session),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let session3 = cookie_pair(&set_cookie);
        let (status, _, _) = call_state(
            &state,
            "GET",
            "/api/settings",
            None,
            Some(&session),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _, _) = call_state(
            &state,
            "GET",
            "/api/settings",
            None,
            Some(&session3),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // Require-login off: warning + sessions revoked.
        let (status, text, _) = call_state(
            &state,
            "PUT",
            "/api/settings",
            Some(r#"{"requireLogin":false}"#),
            Some(&session3),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(
            parse(&text)["warning"]
                .as_str()
                .is_some_and(|w| w.contains("requireLogin is OFF"))
        );
        let (status, _, _) = call_state(&state, "GET", "/api/settings", None, None, &[], lo).await;
        assert_eq!(status, StatusCode::OK);
        // Back on (password exists): fresh cookie issued.
        let (status, text, set_cookie) = call_state(
            &state,
            "PUT",
            "/api/settings",
            Some(r#"{"requireLogin":true}"#),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let session4 = cookie_pair(&set_cookie);
        let (status, _, _) = call_state(&state, "GET", "/api/settings", None, None, &[], lo).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // CLI reset core revokes + opens (server running).
        auth::cli_reset_password(&dir, now_ms()).expect("cli reset");
        let (status, _, _) = call_state(
            &state,
            "GET",
            "/api/settings",
            None,
            Some(&session4),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, text, _) =
            call_state(&state, "GET", "/api/auth/status", None, None, &[], lo).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse(&text)["hasPassword"], json!(false));
        assert_eq!(parse(&text)["requireLogin"], json!(false));
        // Secrets never landed in config.json.
        let config_text = std::fs::read_to_string(dir.join("config.json")).unwrap_or_default();
        assert!(!config_text.contains("wizard-password"), "{config_text}");
        assert!(!config_text.contains("argon2"), "{config_text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Existing install upgrade: no lockout, no wizard,
    /// auto-session covers always-protected routes, first
    /// password set via Settings decides login on.
    #[tokio::test]
    async fn dashboard_auth_existing_install_no_lockout() {
        let dir = std::env::temp_dir().join(format!(
            "auth-existing-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(
            dir.join("config.json"),
            br#"{"requireLogin":true,"password":"legacy-hash","tokenVersion":7}"#,
        )
        .expect("seed config");
        let config = Config {
            data_dir: dir.clone(),
            ..Config::default()
        };
        let state = build_state(&config);
        let lo = "127.0.0.1:12345";
        let parse = |text: &str| serde_json::from_str::<Value>(text).expect("json");
        // Legacy raw requireLogin/password ignored.
        let (status, text, set_cookie) =
            call_state(&state, "GET", "/api/auth/status", None, None, &[], lo).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let view = parse(&text);
        assert_eq!(view["requireLogin"], json!(false));
        assert_eq!(view["hasPassword"], json!(false));
        assert_eq!(view["authenticated"], json!(true));
        let auto = cookie_pair(&set_cookie);
        let (status, _, _) = call_state(
            &state,
            "GET",
            "/api/security/lockouts",
            None,
            Some(&auto),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, text, _) = call_state(&state, "GET", "/api/setup", None, None, &[], lo).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(parse(&text)["status"], json!(false));
        // Require-login on without a password: 400.
        let (status, _, _) = call_state(
            &state,
            "PUT",
            "/api/settings",
            Some(r#"{"requireLogin":true}"#),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // SSO config: named 501 gap.
        let (status, _, _) = call_state(
            &state,
            "PUT",
            "/api/settings",
            Some(r#"{"authMode":"sso","oidcIssuerUrl":"https://idp.example"}"#),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        // First set via Settings (empty current): decides
        // on, revokes the auto-session, issues the caller.
        let (status, text, set_cookie) = call_state(
            &state,
            "PUT",
            "/api/settings",
            Some(r#"{"currentPassword":"","newPassword":"first-password-9"}"#),
            None,
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let session = cookie_pair(&set_cookie);
        let (status, _, _) = call_state(&state, "GET", "/api/settings", None, None, &[], lo).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _, _) =
            call_state(&state, "GET", "/api/settings", None, Some(&auto), &[], lo).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _, _) = call_state(
            &state,
            "GET",
            "/api/settings",
            None,
            Some(&session),
            &[],
            lo,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        // Legacy keys stripped on persist.
        let config_text = std::fs::read_to_string(dir.join("config.json")).expect("config");
        assert!(!config_text.contains("legacy-hash"), "{config_text}");
        assert!(!config_text.contains("tokenVersion"), "{config_text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Concurrent setup POSTs: exactly one winner.
    #[tokio::test]
    async fn dashboard_auth_setup_race_single_winner() {
        let dir = std::env::temp_dir().join(format!(
            "auth-race-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let config = Config {
            data_dir: dir.clone(),
            ..Config::default()
        };
        let state = build_state(&config);
        let lo = "127.0.0.1:12345";
        let first = call_state(
            &state,
            "POST",
            "/api/setup",
            Some(r#"{"password":"race-password-a"}"#),
            None,
            &[],
            lo,
        );
        let second = call_state(
            &state,
            "POST",
            "/api/setup",
            Some(r#"{"skipPassword":true}"#),
            None,
            &[],
            lo,
        );
        let ((status_a, _, cookie_a), (status_b, _, cookie_b)) = tokio::join!(first, second);
        let winners = [status_a, status_b]
            .iter()
            .filter(|status| **status == StatusCode::OK)
            .count();
        assert_eq!(winners, 1, "{status_a} {status_b}");
        let loser_cookie = if status_a == StatusCode::OK {
            cookie_b
        } else {
            cookie_a
        };
        assert!(loser_cookie.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one probe, many surfaces
    async fn vault_status_rotate_and_secret_surfaces() {
        let dir = std::env::temp_dir().join(format!("vault-srv-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let seed = br#"{"kiloApiKey":"synthetic-kilo","tunnelToken":"synthetic-tunnel","localUpstreams":[{"name":"lab","baseUrl":"http://127.0.0.1:9","apiKey":"synthetic-local"}]}"#;
        std::fs::write(dir.join("config.json"), seed).expect("seed");
        let (mut stored, _) = router_core::config_store::load_from_bytes(Some(seed));
        let vault = router_core::vault::Vault::new([7u8; 32]);
        router_core::config_store::apply_vault(&dir, &mut stored, &vault);
        let config = Config {
            data_dir: dir.clone(),
            stored,
            vault: vault.clone(),
            ..Config::default()
        };
        // Status counts, no material.
        let (status, text) = call(&config, "GET", "/api/vault/status", None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(text.contains(r#""enabled":true"#), "{text}");
        assert!(text.contains(r#""sealedCount":2"#), "{text}");
        assert!(text.contains(r#""plaintextCount":0"#), "{text}");
        assert!(!text.contains("synthetic"), "{text}");
        // Settings + export strip plaintext, ciphertext, tunnel.
        for uri in ["/api/settings", "/api/settings/database"] {
            let (status, text) = call(&config, "GET", uri, None).await;
            assert_eq!(status, StatusCode::OK, "{uri} {text}");
            for needle in [
                "synthetic-kilo",
                "synthetic-local",
                "synthetic-tunnel",
                "Ciphertext",
                "WrappedDek",
                "tunnelToken",
            ] {
                assert!(!text.contains(needle), "{uri} leaks {needle}: {text}");
            }
        }
        // Rotate to a new master; file re-wrapped, counts hold.
        let new_key = router_core::vault::b64_encode(&[8u8; 32]);
        let (status, text) = call(
            &config,
            "POST",
            "/api/vault/rotate",
            Some(&format!(r#"{{"masterKey":"{new_key}"}}"#)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(text.contains(r#""rewrapped":2"#), "{text}");
        assert!(text.contains(r#""failures":[]"#), "{text}");
        let persisted = std::fs::read_to_string(dir.join("config.json")).expect("file");
        assert!(!persisted.contains("synthetic"), "{persisted}");
        // Bad rotate key refused; disabled vault refused.
        let (status, _) = call(
            &config,
            "POST",
            "/api/vault/rotate",
            Some(r#"{"masterKey":"bogus"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let disabled = Config {
            data_dir: dir.clone(),
            ..Config::default()
        };
        let (status, text) = call(
            &disabled,
            "POST",
            "/api/vault/rotate",
            Some(&format!(r#"{{"masterKey":"{new_key}"}}"#)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("vault is disabled"), "{text}");
        // 1b-0: unused secret writes named 501.
        let (status, text) = call(
            &config,
            "PUT",
            "/api/settings",
            Some(r#"{"webhookSecret":"synthetic-hook"}"#),
        )
        .await;
        assert_eq!(status.as_u16(), 501, "{text}");
        assert!(text.contains("webhookSecret"), "{text}");
        assert!(!text.contains("synthetic-hook"), "{text}");
        // Secret override header blocked.
        let (status, text) = call(
            &config,
            "PUT",
            "/api/providers/kilocode/overrides",
            Some(r#"{"headers":{"X-Api-Key":"synthetic"}}"#),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        // Import sanitizes connectionState/customModels secrets.
        let (status, text) = call(
            &config,
            "POST",
            "/api/settings/database",
            Some(
                r#"{"connectionState":{"opencode":{"isActive":true,"apiKey":"synthetic-conn"}},"customModels":[{"providerAlias":"oc","id":"m1","type":"llm","apiKey":"synthetic-cm","name":"M"}]}"#,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let persisted = std::fs::read_to_string(dir.join("config.json")).expect("file");
        assert!(!persisted.contains("synthetic-conn"), "{persisted}");
        assert!(!persisted.contains("synthetic-cm"), "{persisted}");
        assert!(persisted.contains("isActive"), "{persisted}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
