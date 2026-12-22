//! Rust port of the dashboard-read recording wrappers: mirrors
//! of the Go wrappers' injection over the native
//! `router_server::{dashboard, activity}` cores (path
//! dependency, so diff replays the landed code, not a second
//! implementation).

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicU64, Ordering};

use router_core::config_store::{
    Combo, LocalUpstream, Plugin, PluginsConfig, Retry, SecurityConfig, StoredConfig,
    default_config, load_config_warnings, load_from_bytes,
};
use router_providers::zen_catalog::{Compatibility, ModelCost, ModelDef};
use router_server::activity::{ActivityStore, Event, InFlight, Tz};
use router_server::dashboard;
use serde::Deserialize;
use serde_json::{Value as Json, json};

fn out(value: Json) -> Result<String, String> {
    // Go json.Marshal: HTML escaping; key order is the
    // dashboard builders' Go map/struct order.
    let text = serde_json::to_string(&value).map_err(|e| e.to_string())?;
    Ok(text
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e"))
}

/// Go unmarshals a null string element as "".
fn null_strings(values: Vec<Option<String>>) -> Vec<String> {
    values.into_iter().map(Option::unwrap_or_default).collect()
}

fn bad_state() -> Result<String, String> {
    out(json!({"error": "bad state"}))
}

/// Go `json.Unmarshal` null-as-zero for non-pointer fields.
fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

macro_rules! state_struct {
    ($name:ident { $($field:ident : $ty:ty),* $(,)? }) => {
        #[derive(Deserialize, Default)]
        #[serde(rename_all = "camelCase", default)]
        struct $name {
            $(
                #[serde(default, deserialize_with = "null_default")]
                $field: $ty,
            )*
        }
    };
}

state_struct!(SecurityIn {
    mode: String,
    allowed_upstreams: Vec<Option<String>>,
    allow_cross_provider_failover: bool,
    unsafe_allow_non_loopback_bind: bool,
    dlp: String,
});

impl From<SecurityIn> for SecurityConfig {
    fn from(s: SecurityIn) -> Self {
        SecurityConfig {
            mode: s.mode,
            allowed_upstreams: null_strings(s.allowed_upstreams),
            allow_cross_provider_failover: s.allow_cross_provider_failover,
            unsafe_allow_non_loopback_bind: s.unsafe_allow_non_loopback_bind,
            dlp: s.dlp,
        }
    }
}

state_struct!(PluginIn {
    enabled: bool,
    level: String
});

impl From<PluginIn> for Plugin {
    fn from(p: PluginIn) -> Self {
        Plugin {
            enabled: p.enabled,
            level: p.level,
        }
    }
}

state_struct!(PluginsIn {
    rtk: PluginIn,
    caveman: PluginIn,
    ponytail: PluginIn,
    adhd: PluginIn,
    antislop: PluginIn,
});

state_struct!(RetryIn {
    max_retries: i64,
    max_timeout_seconds: i64
});

state_struct!(ComboIn { name: String, models: Vec<Option<String>> });

state_struct!(LocalUpstreamIn {
    name: String,
    base_url: String,
    api_key: String
});

state_struct!(ConfigIn {
    port: i64,
    bind: String,
    refresh_interval_ms: i64,
    security: SecurityIn,
    max_body_bytes: i64,
    local_upstreams: Vec<LocalUpstreamIn>,
    kilo_api_key: String,
    kilo_models: Vec<Option<String>>,
    retry: RetryIn,
    combos: Vec<ComboIn>,
    plugins: PluginsIn,
});

impl From<ConfigIn> for StoredConfig {
    fn from(c: ConfigIn) -> Self {
        StoredConfig {
            port: c.port,
            bind: c.bind,
            refresh_interval_ms: c.refresh_interval_ms,
            security: c.security.into(),
            max_body_bytes: c.max_body_bytes,
            local_upstreams: c
                .local_upstreams
                .into_iter()
                .map(|u| LocalUpstream {
                    name: u.name,
                    base_url: u.base_url,
                    api_key: u.api_key,
                })
                .collect(),
            kilo_api_key: c.kilo_api_key,
            kilo_models: null_strings(c.kilo_models),
            retry: Retry {
                max_retries: c.retry.max_retries,
                max_timeout_seconds: c.retry.max_timeout_seconds,
            },
            combos: c
                .combos
                .into_iter()
                .map(|combo| Combo {
                    name: combo.name,
                    models: null_strings(combo.models),
                })
                .collect(),
            plugins: PluginsConfig {
                rtk: c.plugins.rtk.into(),
                caveman: c.plugins.caveman.into(),
                ponytail: c.plugins.ponytail.into(),
                adhd: c.plugins.adhd.into(),
                antislop: c.plugins.antislop.into(),
            },
            raw: None,
        }
    }
}

state_struct!(CompatIn {
    supports_reasoning_effort: bool,
    supports_developer_role: bool,
    thinking_format: String,
});

state_struct!(CostIn {
    input: i64,
    output: i64,
    cache_read: i64,
    cache_write: i64
});

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ModelIn {
    #[serde(default, deserialize_with = "null_default")]
    id: String,
    #[serde(default, deserialize_with = "null_default")]
    name: String,
    #[serde(default, deserialize_with = "null_default")]
    source: String,
    #[serde(default, deserialize_with = "null_default")]
    reasoning: bool,
    #[serde(default, deserialize_with = "null_default")]
    context_window: i64,
    #[serde(default, deserialize_with = "null_default")]
    max_tokens: i64,
    #[serde(default, deserialize_with = "null_default")]
    input: Vec<Option<String>>,
    #[serde(default, deserialize_with = "null_default")]
    compat: CompatIn,
    #[serde(default, deserialize_with = "null_default")]
    cost: CostIn,
    #[serde(default, deserialize_with = "null_default")]
    wire_api: String,
    supports_tools: Option<bool>,
    #[serde(default, deserialize_with = "null_default")]
    paid: bool,
}

impl From<ModelIn> for ModelDef {
    fn from(m: ModelIn) -> Self {
        ModelDef {
            id: m.id,
            name: m.name,
            source: m.source,
            reasoning: m.reasoning,
            context_window: m.context_window,
            max_tokens: m.max_tokens,
            input: null_strings(m.input),
            compat: Compatibility {
                supports_reasoning_effort: m.compat.supports_reasoning_effort,
                supports_developer_role: m.compat.supports_developer_role,
                thinking_format: m.compat.thinking_format,
            },
            cost: ModelCost {
                input: m.cost.input,
                output: m.cost.output,
                cache_read: m.cost.cache_read,
                cache_write: m.cost.cache_write,
            },
            wire_api: m.wire_api,
            supports_tools: m.supports_tools,
            paid: m.paid,
        }
    }
}

fn parse<T: serde::de::DeserializeOwned>(state: &str) -> Option<T> {
    serde_json::from_str(state).ok()
}

/// Port of `DashViewsJSON`.
pub fn dash_views_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct In {
        #[serde(default, deserialize_with = "null_default")]
        config: ConfigIn,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    let config: StoredConfig = input.config.into();
    out(json!({
        "security": dashboard::security_view(&config.security),
        "settings": dashboard::settings_view(&config),
    }))
}

/// Port of `DashConfigJSON`.
pub fn dash_config_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct In {
        saved_content: Option<String>,
        #[serde(default, deserialize_with = "null_default")]
        running: ConfigIn,
        #[serde(default, deserialize_with = "null_default")]
        upstreams: Vec<Option<String>>,
        #[serde(default, deserialize_with = "null_default")]
        port_flag: bool,
        #[serde(default, deserialize_with = "null_default")]
        bind_flag: bool,
        #[serde(default, deserialize_with = "null_default", rename = "unsafe")]
        unsafe_flag: bool,
        #[serde(default, deserialize_with = "null_default")]
        can_restart: bool,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    let content = input.saved_content.as_deref().map(str::as_bytes);
    let (saved, invalid) = load_from_bytes(content);
    let warnings = load_config_warnings("CONFIG_PATH", content);
    let running: StoredConfig = input.running.into();
    out(dashboard::config_view(&dashboard::ConfigViewInput {
        path: "CONFIG_PATH",
        exists: input.saved_content.is_some(),
        invalid,
        warnings,
        saved: &saved,
        running: &running,
        upstreams: null_strings(input.upstreams),
        port_flag: input.port_flag,
        bind_flag: input.bind_flag,
        unsafe_allow_non_loopback: input.unsafe_flag,
        can_restart: input.can_restart,
    }))
}

/// Port of `DashDoctorJSON`.
pub fn dash_doctor_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct In {
        #[serde(default, deserialize_with = "null_default")]
        version: String,
        config_content: Option<String>,
        #[serde(default, deserialize_with = "null_default")]
        security: SecurityIn,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    let content = input.config_content.as_deref().map(str::as_bytes);
    let warnings = load_config_warnings("CONFIG_PATH", content);
    let security: SecurityConfig = input.security.into();
    out(dashboard::doctor_view(&input.version, &warnings, &security))
}

/// Port of `DashRelayJSON`.
pub fn dash_relay_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct In {
        content: Option<String>,
        #[serde(default, deserialize_with = "null_default")]
        security: SecurityIn,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    let security: SecurityConfig = input.security.into();
    out(dashboard::relay_view(
        input.content.as_deref().map(str::as_bytes),
        &security,
    ))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct HealthIn {
    #[serde(default, deserialize_with = "null_default")]
    version: String,
    #[serde(default, deserialize_with = "null_default")]
    uptime_seconds: i64,
    #[serde(default, deserialize_with = "null_default")]
    port: i64,
    #[serde(default, deserialize_with = "null_default")]
    models: Vec<ModelIn>,
    #[serde(default, deserialize_with = "null_default")]
    upstreams: Vec<Option<String>>,
    #[serde(default, deserialize_with = "null_default")]
    security: SecurityIn,
    relay_content: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    ready: bool,
    #[serde(default, deserialize_with = "null_default")]
    refreshing: bool,
}

impl HealthIn {
    fn parts(
        self,
    ) -> (
        Vec<ModelDef>,
        dashboard::RelayState,
        SecurityConfig,
        String,
        i64,
        i64,
        bool,
        bool,
    ) {
        let security: SecurityConfig = self.security.into();
        let relay = dashboard::visible_relay(
            dashboard::parse_relay_state(self.relay_content.as_deref().map(str::as_bytes)),
            &security,
        );
        let models: Vec<ModelDef> = self.models.into_iter().map(ModelDef::from).collect();
        let upstreams = null_strings(self.upstreams);
        let models = catalog_models(models, &upstreams, &security, self.ready, self.refreshing);
        (
            models,
            relay,
            security,
            self.version,
            // startedAt = now-uptime-500ms as a Go time.Duration
            // (int64 ns, wrapping); int(Since) truncates toward
            // zero, so negative uptimes land one higher.
            self.uptime_seconds
                .wrapping_mul(1_000_000_000)
                .wrapping_add(500_000_000)
                / 1_000_000_000,
            self.port,
            // The wrapper's single refresh pass has not finished
            // while refreshing, so ready is still false there.
            self.ready && !self.refreshing,
            self.refreshing,
        )
    }
}

/// Port of `DashHealthJSON`.
pub fn dash_health_json(state: String) -> Result<String, String> {
    let Some(input) = parse::<HealthIn>(&state) else {
        return bad_state();
    };
    let (models, relay, security, _version, uptime, _port, ready, refreshing) = input.parts();
    out(dashboard::health_view(
        uptime, &models, ready, refreshing, &relay, &security,
    ))
}

/// Port of `DashStatusJSON`.
pub fn dash_status_json(state: String) -> Result<String, String> {
    let Some(input) = parse::<HealthIn>(&state) else {
        return bad_state();
    };
    let (models, relay, security, version, uptime, port, _ready, _refreshing) = input.parts();
    out(dashboard::status_view(
        &version, uptime, port, &models, &relay, &security,
    ))
}

/// The Go wrapper builds the request with `httptest.NewRequest`,
/// which panics on a malformed request target (spaces/controls
/// in the query). Mirror the panic so fuzz sees the same throw.
fn check_query(query: &str) -> Result<(), String> {
    if let Some(at) = query.find(' ') {
        return Err(format!(
            "invalid NewRequest arguments; malformed HTTP version \"{} HTTP/1.0\"",
            &query[at + 1..]
        ));
    }
    if query.chars().any(char::is_control) {
        return Err("invalid NewRequest arguments".to_string());
    }
    Ok(())
}

/// Mirror the wrapper catalog: seed dedupe by id (last value,
/// first position), then a completed refresh replaces each
/// allowed upstream's models in registry order. A refresh in
/// flight has applied nothing yet.
fn catalog_models(
    models: Vec<ModelDef>,
    upstreams: &[String],
    security: &SecurityConfig,
    ready: bool,
    refreshing: bool,
) -> Vec<ModelDef> {
    fn set(
        order: &mut Vec<String>,
        by_id: &mut std::collections::BTreeMap<String, ModelDef>,
        model: ModelDef,
    ) {
        if !by_id.contains_key(&model.id) {
            order.push(model.id.clone());
        }
        by_id.insert(model.id.clone(), model);
    }
    let mut order: Vec<String> = Vec::new();
    let mut by_id: std::collections::BTreeMap<String, ModelDef> = std::collections::BTreeMap::new();
    for model in &models {
        set(&mut order, &mut by_id, model.clone());
    }
    if ready && !refreshing {
        for id in upstreams {
            if !router_server::failover::upstream_allowed(security, id) {
                continue;
            }
            order.retain(|model_id| by_id[model_id].source != *id);
            // Deleted ids leave by_id too, so re-adding appends.
            by_id.retain(|_, model| model.source != *id);
            for model in models.iter().filter(|m| m.source == *id) {
                set(&mut order, &mut by_id, model.clone());
            }
        }
    }
    order
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect()
}

/// Port of `DashLogsJSON`.
pub fn dash_logs_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct In {
        content: Option<String>,
        #[serde(default, deserialize_with = "null_default")]
        repeat: i64,
        #[serde(default, deserialize_with = "null_default")]
        query: String,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    check_query(&input.query)?;
    let body: Option<Vec<u8>> = if input.repeat > 0 {
        let repeat = input.repeat.min(300_000);
        let base = input.content.as_deref().unwrap_or_default();
        let mut text = String::new();
        for i in 0..repeat {
            text.push_str(base);
            text.push('-');
            text.push_str(&i.to_string());
            text.push('\n');
        }
        Some(text.into_bytes())
    } else {
        input.content.map(String::into_bytes)
    };
    let tail = body.as_ref().map(|bytes| {
        let start = bytes.len().saturating_sub(512 * 1024);
        (&bytes[start..], start > 0)
    });
    out(dashboard::logs_view("LOG_PATH", tail, Some(&input.query)))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct EventIn {
    #[serde(default, deserialize_with = "null_default")]
    id: i64,
    #[serde(default, deserialize_with = "null_default")]
    timestamp: i64,
    #[serde(default, deserialize_with = "null_default")]
    kind: String,
    #[serde(default, deserialize_with = "null_default")]
    model: String,
    #[serde(default, deserialize_with = "null_default")]
    requested_model: String,
    #[serde(default, deserialize_with = "null_default")]
    upstream: String,
    #[serde(default, deserialize_with = "null_default")]
    input_tokens: i64,
    #[serde(default, deserialize_with = "null_default")]
    output_tokens: i64,
    cached_tokens: Option<i64>,
    #[serde(default, deserialize_with = "null_default")]
    duration_ms: i64,
    #[serde(default, deserialize_with = "null_default")]
    status: String,
    status_code: Option<i64>,
    #[serde(default, deserialize_with = "null_default")]
    finish_reason: String,
    tool_calls: Option<i64>,
    #[serde(default, deserialize_with = "null_default")]
    failover_from: String,
    #[serde(default, deserialize_with = "null_default")]
    client: String,
}

impl From<EventIn> for Event {
    fn from(e: EventIn) -> Self {
        Event {
            id: e.id,
            timestamp: e.timestamp,
            kind: e.kind,
            model: e.model,
            requested_model: e.requested_model,
            upstream: e.upstream,
            input_tokens: e.input_tokens,
            output_tokens: e.output_tokens,
            cached_tokens: e.cached_tokens,
            duration_ms: e.duration_ms,
            status: e.status,
            status_code: e.status_code,
            finish_reason: e.finish_reason,
            tool_calls: e.tool_calls,
            failover_from: e.failover_from,
            client: e.client,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct InFlightIn {
    #[serde(default, deserialize_with = "null_default")]
    id: i64,
    #[serde(default, deserialize_with = "null_default")]
    timestamp: i64,
    #[serde(default, deserialize_with = "null_default")]
    client: String,
    #[serde(default, deserialize_with = "null_default")]
    model: String,
    #[serde(default, deserialize_with = "null_default")]
    requested_model: String,
    #[serde(default, deserialize_with = "null_default")]
    upstream: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ActivityIn {
    #[serde(default, deserialize_with = "null_default")]
    events: Vec<EventIn>,
    #[serde(default, deserialize_with = "null_default")]
    in_flight: Vec<InFlightIn>,
    #[serde(default, deserialize_with = "null_default")]
    query: String,
    #[serde(default, deserialize_with = "null_default")]
    now: i64,
    #[serde(default, deserialize_with = "null_default")]
    offset_seconds: i64,
}

fn activity_store(input: ActivityIn) -> (ActivityStore, std::path::PathBuf, String, i64) {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "dash-activity-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut store = ActivityStore::open_with_tz(&dir, Tz::fixed(input.offset_seconds as i32));
    store.import_events(input.events.into_iter().map(Event::from).collect(), false);
    for flight in input.in_flight {
        store.start_request(InFlight {
            id: flight.id,
            timestamp: flight.timestamp,
            client: flight.client,
            model: flight.model,
            requested_model: flight.requested_model,
            upstream: flight.upstream,
        });
    }
    (store, dir, input.query, input.now)
}

/// Port of `DashUsageJSON`.
pub fn dash_usage_json(state: String) -> Result<String, String> {
    let Some(input) = parse::<ActivityIn>(&state) else {
        return bad_state();
    };
    check_query(&input.query)?;
    let (store, dir, query, now) = activity_store(input);
    let view = dashboard::usage_view(&store, Some(&query), now);
    let _ = std::fs::remove_dir_all(&dir);
    out(view)
}

/// Port of `DashEventsJSON`.
pub fn dash_events_json(state: String) -> Result<String, String> {
    let Some(input) = parse::<ActivityIn>(&state) else {
        return bad_state();
    };
    check_query(&input.query)?;
    let (mut store, dir, query, now) = activity_store(input);
    let view = dashboard::events_view(&mut store, Some(&query), now);
    let _ = std::fs::remove_dir_all(&dir);
    out(view)
}

/// Go `peerIP`: `net.SplitHostPort` host, or the whole address
/// when it does not split.
fn peer_ip(remote: &str) -> &str {
    if let Some(rest) = remote.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let after = &rest[end + 1..];
            if after.starts_with(':') {
                return &rest[..end];
            }
        }
        return remote;
    }
    match remote.rfind(':') {
        Some(at) if !remote[..at].contains(':') => &remote[..at],
        _ => remote,
    }
}

/// Port of `DashAdminJSON`.
pub fn dash_admin_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct In {
        #[serde(default, deserialize_with = "null_default")]
        peer: String,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    if dashboard::is_loopback_host(peer_ip(&input.peer)) {
        let (saved, invalid) = load_from_bytes(None);
        let running = default_config();
        let view = dashboard::config_view(&dashboard::ConfigViewInput {
            path: "CONFIG_PATH",
            exists: false,
            invalid,
            warnings: Vec::new(),
            saved: &saved,
            running: &running,
            upstreams: vec!["zen".to_string(), "kilo".to_string()],
            port_flag: false,
            bind_flag: false,
            unsafe_allow_non_loopback: false,
            can_restart: false,
        });
        Ok(format!("200 {}", out(view)?))
    } else {
        Ok(format!(
            "403 {}",
            out(dashboard::err_body(dashboard::ADMIN_FORBIDDEN_MESSAGE))?
        ))
    }
}

/// Port of `DashHarnessJSON`.
pub fn dash_harness_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct In {
        #[serde(default, deserialize_with = "null_default")]
        claimed: String,
        #[serde(default, deserialize_with = "null_default")]
        user_agent: String,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    out(json!({
        "client": dashboard::detect_harness(Some(&input.claimed), Some(&input.user_agent))
    }))
}

/// Port of `DashExtractUsageJSON`.
pub fn dash_extract_usage_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct In {
        body: Json,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    match dashboard::extract_usage(&input.body) {
        None => out(json!({"usage": null})),
        Some(usage) => out(json!({"usage": {
            "cached": usage.cached,
            "hasCached": usage.has_cached,
            "input": usage.input,
            "output": usage.output,
        }})),
    }
}
