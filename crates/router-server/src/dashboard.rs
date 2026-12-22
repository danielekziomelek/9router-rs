//! Dashboard read APIs, ported from bansos-router-go
//! `internal/server` (`server.go` health/status/usage/events,
//! `admin.go` config/logs/doctor/relay views).
//!
//! The `/bansos-go/*` path prefix is kept for parity with the
//! bansos dashboard clients; the existing `/healthz` and
//! `/api/providers` routes are untouched. Ported reads:
//! `/health`, `/bansos-go/status`, `/bansos-go/usage`,
//! `/bansos-go/events`, `/bansos-go/config`, `/bansos-go/logs`,
//! `/bansos-go/doctor` (lite: `update: null`, `harnesses: []` —
//! update-check and harness setup are not ported yet) and
//! `/bansos-go/relay`. Deferred: backup (it exports the saved
//! config, which can carry keys), adapters/render, autostart,
//! and every write/mutation endpoint (config save, restart,
//! relay mutation/probe, activity clear, restore, adapters
//! apply) plus the UI bundle.
//!
//! Admin reads (`config`, `logs`, `doctor`) are loopback-only
//! with the original's 403 message; the other reads match the
//! original's exposure. `settingsView` carries no key material:
//! the Kilo key and local-upstream keys are not fields of the
//! view at all, exactly as in the original.
//!
//! Recorded/diffed/gated in `porting/units/dashboard-read`.
//! Payload objects are built in the original's Go map-marshal
//! (sorted-key) order; nested structs keep their Go field order.

use router_core::config_store::{DEFAULT_BODY_BYTES, SecurityConfig, StoredConfig};
use router_providers::zen_catalog::ModelDef;
use serde_json::{Value, json};

use crate::activity::ActivityStore;
use crate::failover::upstream_allowed;

/// The admin loopback guard's 403 message, verbatim.
pub const ADMIN_FORBIDDEN_MESSAGE: &str =
    "settings can only be changed from the machine running bansos-go";

/// `errBody`: `{"error":{"message":...}}`.
#[must_use]
pub fn err_body(message: &str) -> Value {
    json!({ "error": { "message": message } })
}

/// `securityView`: mode/dlp/allowlist/failover, nothing else.
#[must_use]
pub fn security_view(security: &SecurityConfig) -> Value {
    json!({
        "allowCrossProviderFailover": security.allow_cross_provider_failover,
        "allowedUpstreams": security.allowed_upstreams,
        "dlp": security.dlp,
        "mode": security.mode,
    })
}

/// `settingsView`: the dashboard settings shape. No key fields
/// exist here — `kiloApiKey` and local-upstream `apiKey` never
/// leave the process through this view.
#[must_use]
pub fn settings_view(config: &StoredConfig) -> Value {
    let max_body = if config.max_body_bytes <= 0 {
        DEFAULT_BODY_BYTES
    } else {
        config.max_body_bytes
    };
    let combos: Vec<Value> = config
        .combos
        .iter()
        .map(|combo| json!({ "name": combo.name, "models": combo.models }))
        .collect();
    let plugin = |plugin: &router_core::config_store::Plugin| json!({ "enabled": plugin.enabled, "level": plugin.level });
    json!({
        "bind": config.bind,
        "combos": combos,
        "maxBodyBytes": max_body,
        "plugins": {
            "rtk": plugin(&config.plugins.rtk),
            "caveman": plugin(&config.plugins.caveman),
            "ponytail": plugin(&config.plugins.ponytail),
            "adhd": plugin(&config.plugins.adhd),
            "antislop": plugin(&config.plugins.antislop),
        },
        "port": config.port,
        "refreshIntervalMs": config.refresh_interval_ms,
        "retry": {
            "maxRetries": config.retry.max_retries,
            "maxTimeoutSeconds": config.retry.max_timeout_seconds,
        },
        "security": security_view(&config.security),
    })
}

/// The `restartRequired` list from `configView`, in the
/// original's check order.
#[must_use]
pub fn restart_required(saved: &StoredConfig, running: &StoredConfig) -> Vec<&'static str> {
    let mut required = Vec::new();
    if security_view(&saved.security) != security_view(&running.security) {
        required.push("security");
    }
    if saved.refresh_interval_ms != running.refresh_interval_ms {
        required.push("refreshIntervalMs");
    }
    if saved.port != running.port {
        required.push("port");
    }
    if saved.bind != running.bind {
        required.push("bind");
    }
    let body = |config: &StoredConfig| {
        if config.max_body_bytes <= 0 {
            DEFAULT_BODY_BYTES
        } else {
            config.max_body_bytes
        }
    };
    if body(saved) != body(running) {
        required.push("maxBodyBytes");
    }
    required
}

/// Inputs for [`config_view`], injected by the handler (saved
/// config re-loaded from disk, running config from state).
#[allow(clippy::struct_excessive_bools)] // mirrors configView fields
pub struct ConfigViewInput<'a> {
    pub path: &'a str,
    pub exists: bool,
    pub invalid: bool,
    pub warnings: Vec<String>,
    pub saved: &'a StoredConfig,
    pub running: &'a StoredConfig,
    pub upstreams: Vec<String>,
    pub port_flag: bool,
    pub bind_flag: bool,
    pub unsafe_allow_non_loopback: bool,
    pub can_restart: bool,
}

/// `configView`: `GET /bansos-go/config`.
#[must_use]
pub fn config_view(input: &ConfigViewInput<'_>) -> Value {
    json!({
        "canRestart": input.can_restart,
        "exists": input.exists,
        "flags": {
            "bind": input.bind_flag,
            "port": input.port_flag,
            "unsafeAllowNonLoopback": input.unsafe_allow_non_loopback,
        },
        "invalid": input.invalid,
        "path": input.path,
        "restartRequired": restart_required(input.saved, input.running),
        "running": settings_view(input.running),
        "saved": settings_view(input.saved),
        "upstreams": input.upstreams,
        "warnings": input.warnings,
    })
}

/// Catalog models deduped by id, first occurrence wins (the
/// original catalog is a by-id map with insertion order).
fn deduped(models: &[ModelDef]) -> Vec<&ModelDef> {
    let mut seen = std::collections::BTreeSet::new();
    models
        .iter()
        .filter(|model| seen.insert(model.id.as_str()))
        .collect()
}

/// `providerCounts`: per-source model counts in first-appearance
/// order, with the strict-allowlist verdict per source.
#[must_use]
pub fn provider_counts(models: &[ModelDef], security: &SecurityConfig) -> Value {
    let mut order: Vec<&str> = Vec::new();
    let mut counts: std::collections::BTreeMap<&str, i64> = std::collections::BTreeMap::new();
    for model in deduped(models) {
        if !counts.contains_key(model.source.as_str()) {
            order.push(model.source.as_str());
        }
        *counts.entry(model.source.as_str()).or_insert(0) += 1;
    }
    Value::Array(
        order
            .into_iter()
            .map(|id| {
                json!({
                    "allowed": upstream_allowed(security, id),
                    "id": id,
                    "models": counts[id],
                })
            })
            .collect(),
    )
}

/// Servable model ids (strict allowlist applied), catalog order.
#[must_use]
pub fn servable_ids(models: &[ModelDef], security: &SecurityConfig) -> Vec<String> {
    deduped(models)
        .into_iter()
        .filter(|model| upstream_allowed(security, &model.source))
        .map(|model| model.id.clone())
        .collect()
}

/// One saved relay (`relayEntry`); label/addedAt omit when empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelayEntry {
    pub url: String,
    pub label: String,
    pub added_at: String,
}

/// Saved relay state (`relayState` in `relay-state.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelayState {
    pub enabled: bool,
    pub url: String,
    pub relays: Vec<RelayEntry>,
}

/// `loadRelayState`: absent/corrupt content yields the empty
/// state; field type mismatches zero that field, as Go
/// `json.Unmarshal` into the struct does.
#[must_use]
pub fn parse_relay_state(content: Option<&[u8]>) -> RelayState {
    let mut state = RelayState::default();
    let Some(content) = content else {
        return state;
    };
    let Ok(value) = serde_json::from_slice::<Value>(content) else {
        return state;
    };
    let Some(object) = value.as_object() else {
        return state;
    };
    if let Some(enabled) = object.get("enabled").and_then(Value::as_bool) {
        state.enabled = enabled;
    }
    if let Some(url) = object.get("url").and_then(Value::as_str) {
        state.url = url.to_string();
    }
    if let Some(relays) = object.get("relays").and_then(Value::as_array) {
        state.relays = relays
            .iter()
            .map(|entry| {
                let field = |key: &str| {
                    entry
                        .get(key)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                };
                RelayEntry {
                    url: field("url"),
                    label: field("label"),
                    added_at: field("addedAt"),
                }
            })
            .collect();
    }
    state
}

/// `visibleRelay`: strict mode forces `enabled` off in every
/// view (the saved state itself is untouched).
#[must_use]
pub fn visible_relay(mut state: RelayState, security: &SecurityConfig) -> RelayState {
    if security.strict() {
        state.enabled = false;
    }
    state
}

fn relay_entry_view(entry: &RelayEntry) -> Value {
    let mut object = serde_json::Map::new();
    object.insert("url".to_string(), json!(entry.url));
    if !entry.label.is_empty() {
        object.insert("label".to_string(), json!(entry.label));
    }
    if !entry.added_at.is_empty() {
        object.insert("addedAt".to_string(), json!(entry.added_at));
    }
    Value::Object(object)
}

/// `relayView`: `GET /bansos-go/relay`.
#[must_use]
pub fn relay_view(content: Option<&[u8]>, security: &SecurityConfig) -> Value {
    let state = visible_relay(parse_relay_state(content), security);
    json!({
        "enabled": state.enabled,
        "locked": security.strict(),
        "relays": state.relays.iter().map(relay_entry_view).collect::<Vec<_>>(),
        "securityMode": security.mode,
        "url": state.url,
    })
}

fn relay_summary(state: &RelayState) -> Value {
    json!({ "enabled": state.enabled, "url": state.url })
}

/// `handleHealth` payload: `GET /health`.
#[must_use]
pub fn health_view(
    uptime_seconds: i64,
    models: &[ModelDef],
    catalog_ready: bool,
    catalog_refreshing: bool,
    relay: &RelayState,
    security: &SecurityConfig,
) -> Value {
    json!({
        "catalogReady": catalog_ready,
        "catalogRefreshing": catalog_refreshing,
        "modelCount": servable_ids(models, security).len(),
        "relay": relay_summary(relay),
        "security": {
            "allowCrossProviderFailover": security.allow_cross_provider_failover,
            "allowedUpstreams": security.allowed_upstreams,
            "mode": security.mode,
        },
        "status": "ok",
        "uptimeSeconds": uptime_seconds,
    })
}

/// `handleStatus` payload: `GET /bansos-go/status`. The
/// original spreads a cached `update` object in when known;
/// update-check is not ported, so the field is absent (the
/// recording pins the peek-null shape).
#[must_use]
pub fn status_view(
    version: &str,
    uptime_seconds: i64,
    port: i64,
    models: &[ModelDef],
    relay: &RelayState,
    security: &SecurityConfig,
) -> Value {
    let servable = servable_ids(models, security);
    json!({
        "modelCount": servable.len(),
        "models": servable,
        "port": port,
        "providers": provider_counts(models, security),
        "relay": relay_summary(relay),
        "security": security_view(security),
        "status": "ok",
        "uptimeSeconds": uptime_seconds,
        "version": version,
    })
}

/// `handleDoctor` payload, lite: version/configWarnings/
/// security are real; `update: null` and `harnesses: []` are
/// the original's own shapes when the update check fails and
/// no harness statuses exist (both subsystems unported).
#[must_use]
pub fn doctor_view(version: &str, warnings: &[String], security: &SecurityConfig) -> Value {
    json!({
        "configWarnings": warnings,
        "harnesses": [],
        "security": security_view(security),
        "update": null,
        "version": version,
    })
}

/// `tailLines` over the last bytes of the log file: `buf` is at
/// most the final 512KiB, `truncated` says the file was longer
/// (the first partial line is dropped). Invalid UTF-8 becomes
/// U+FFFD per byte, as Go string handling + marshal does.
///
/// # Panics
/// On negative `max`, like the original's slice arithmetic.
#[must_use]
pub fn tail_lines(buf: &[u8], truncated: bool, max: i64) -> Vec<String> {
    let text = go_utf8_lossy(buf);
    let mut lines: Vec<&str> = text.split('\n').collect();
    if truncated && !lines.is_empty() {
        lines.remove(0);
    }
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let max = usize::try_from(max).expect("tailLines max must not be negative");
    if lines.len() > max {
        lines = lines.split_off(lines.len() - max);
    }
    lines.into_iter().map(str::to_string).collect()
}

/// Go string-from-bytes + JSON marshal replacement: each invalid
/// UTF-8 byte becomes one U+FFFD.
fn go_utf8_lossy(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                out.push_str(std::str::from_utf8(&rest[..valid]).unwrap_or_default());
                out.push('\u{fffd}');
                rest = &rest[valid + 1..];
            }
        }
    }
    out
}

/// First value of `key` in a raw query string, URL-decoded
/// (`url.Values.Get`): `+` is a space, `%XX` a byte; a pair
/// that fails to decode is skipped, as Go `ParseQuery` does.
#[must_use]
pub fn query_get(query: Option<&str>, key: &str) -> String {
    let Some(query) = query else {
        return String::new();
    };
    for pair in query.split('&') {
        // Go ParseQuery drops empty pairs and any pair
        // containing a semicolon or a bad escape.
        if pair.is_empty() || pair.contains(';') {
            continue;
        }
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let (Some(name), Some(value)) = (query_unescape(name), query_unescape(value)) else {
            continue;
        };
        if name == key {
            return value;
        }
    }
    String::new()
}

fn query_unescape(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                let hex = text.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    // Go keeps the decoded bytes as a string even when they are
    // not valid UTF-8; downstream compares/window names then
    // simply miss. Lossy is equivalent for those uses, and the
    // recorded wrapper normalizes the same way via JSON.
    Some(String::from_utf8_lossy(&out).into_owned())
}

fn window_param(query: Option<&str>) -> String {
    let window = query_get(query, "window");
    if window.is_empty() {
        "all".to_string()
    } else {
        window
    }
}

/// `GET /bansos-go/usage?window=`.
#[must_use]
pub fn usage_view(store: &ActivityStore, query: Option<&str>, now_ms: i64) -> Value {
    serde_json::to_value(store.stats(&window_param(query), now_ms)).unwrap_or_else(|_| json!({}))
}

/// `GET /bansos-go/events?limit=&window=`: limit defaults to
/// 100, capped at 500, non-positive/unparseable keeps default.
#[must_use]
pub fn events_view(store: &mut ActivityStore, query: Option<&str>, now_ms: i64) -> Value {
    let mut limit: i64 = 100;
    if let Ok(parsed) = query_get(query, "limit").parse::<i64>()
        && parsed > 0
    {
        limit = parsed.min(500);
    }
    let events = store.get_events(limit, &window_param(query), now_ms);
    let in_flight = store.get_in_flight(now_ms);
    json!({
        "events": serde_json::to_value(events).unwrap_or_else(|_| json!([])),
        "inFlight": serde_json::to_value(in_flight).unwrap_or_else(|_| json!([])),
    })
}

/// `GET /bansos-go/logs?lines=`: lines defaults to 200, capped
/// at 2000. `tail` is the file's last bytes (512KiB cap applied
/// by the caller) plus whether it was truncated; `None` is a
/// missing/unreadable file.
#[must_use]
pub fn logs_view(path: &str, tail: Option<(&[u8], bool)>, query: Option<&str>) -> Value {
    let mut max: i64 = 200;
    if let Ok(parsed) = query_get(query, "lines").parse::<i64>()
        && parsed > 0
    {
        max = parsed.min(2000);
    }
    let lines = match tail {
        Some((buf, truncated)) => tail_lines(buf, truncated, max),
        None => Vec::new(),
    };
    json!({ "lines": lines, "path": path })
}

/// `isLoopbackHost` (security `IsLoopbackBind`): `localhost`,
/// 127/8, `::1`, and `::ffff:127.x` mapped forms.
#[must_use]
pub fn is_loopback_host(host: &str) -> bool {
    if go_lower(host.trim()) == "localhost" {
        return true;
    }
    let address = unwrap_bracket(host);
    if let Some(mapped) = mapped_v4(&address) {
        return is_loopback_host(&mapped);
    }
    if address.contains('.')
        && let Ok(ip) = address.parse::<std::net::Ipv4Addr>()
    {
        return ip.octets()[0] == 127;
    }
    address.contains(':')
        && address
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|ip| ip == std::net::Ipv6Addr::LOCALHOST)
}

fn unwrap_bracket(text: &str) -> String {
    let trimmed = go_lower(text.trim());
    if trimmed.len() >= 2 && trimmed.starts_with('[') && trimmed.ends_with(']') {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed
    }
}

/// `^::ffff:(\d{1,3}(?:\.\d{1,3}){3})$` on the lowercased host.
fn mapped_v4(address: &str) -> Option<String> {
    let rest = address.strip_prefix("::ffff:")?;
    let parts: Vec<&str> = rest.split('.').collect();
    if parts.len() != 4
        || parts.iter().any(|part| {
            part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit())
        })
    {
        return None;
    }
    Some(rest.to_string())
}

/// Go `strings.ToLower`: simple per-rune mapping (U+0130 -> i,
/// Sigma -> sigma even word-finally), unlike Rust's full
/// lowercase which expands U+0130 and uses final sigma.
fn go_lower(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\u{130}' => out.push('i'),
            '\u{3a3}' => out.push('\u{3c3}'),
            _ => out.extend(c.to_lowercase()),
        }
    }
    out
}

/// `DetectHarness`: names the calling client for activity from
/// the `x-bansos-client` claim, else the user agent.
#[must_use]
pub fn detect_harness(claimed: Option<&str>, user_agent: Option<&str>) -> String {
    let claimed = go_lower(claimed.unwrap_or_default().trim());
    if harness_claim_valid(&claimed) {
        return claimed;
    }
    let ua = go_lower(user_agent.unwrap_or_default());
    let has = |needle: &str| ua.contains(needle);
    if has("oh-my-pi") || has("omp/") || has("omp ") || ua == "omp" {
        "omp"
    } else if ua.starts_with("pi/") || has("pi/") || has("pi-coding-agent") || has("pi-bansos") {
        "pi"
    } else if has("claude-code") || has("claude_code") || has("claude-cli") || has("anthropic") {
        "claude-code"
    } else if has("opencode") {
        "opencode"
    } else if has("aider") {
        "aider"
    } else if has("codex") {
        "codex"
    } else if has("goose") {
        "goose"
    } else if has("cline") {
        "cline"
    } else if has("roo") {
        "roo"
    } else if has("continue") {
        "continue"
    } else if has("hermes") {
        "hermes"
    } else if has("jcode") {
        "jcode"
    } else if has("openclaw") {
        "openclaw"
    } else if has("deepseek") || has("dsh/") {
        "dsh"
    } else if has("9router") {
        "9router"
    } else if has("litellm") {
        "litellm"
    } else if has("curl") {
        "curl"
    } else {
        "gateway"
    }
    .to_string()
}

/// `^[a-z0-9][a-z0-9._/-]{0,31}$` on the lowercased claim.
fn harness_claim_valid(claimed: &str) -> bool {
    let bytes = claimed.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    let first = bytes[0];
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    bytes[1..].iter().all(|byte| {
        byte.is_ascii_lowercase()
            || byte.is_ascii_digit()
            || matches!(byte, b'.' | b'_' | b'/' | b'-')
    })
}

/// Token usage extracted from a completion body (`tokenUsage`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input: i64,
    pub output: i64,
    pub cached: i64,
    pub has_cached: bool,
}

/// `extractUsage`: prompt/completion (or input/output) token
/// counts plus cached-token details; `None` unless both main
/// counts are numbers.
#[must_use]
pub fn extract_usage(body: &Value) -> Option<TokenUsage> {
    let usage = body.get("usage")?.as_object()?;
    let num = |keys: &[&str]| -> Option<f64> {
        keys.iter()
            .find_map(|key| usage.get(*key).and_then(Value::as_f64))
    };
    let prompt = num(&["prompt_tokens", "input_tokens"])?;
    let completion = num(&["completion_tokens", "output_tokens"])?;
    let mut out = TokenUsage {
        input: go_int(prompt),
        output: go_int(completion),
        cached: 0,
        has_cached: false,
    };
    for key in ["prompt_tokens_details", "input_tokens_details"] {
        if let Some(cached) = usage
            .get(key)
            .and_then(|details| details.get("cached_tokens"))
            .and_then(Value::as_f64)
        {
            out.cached = go_int(cached);
            out.has_cached = true;
        }
    }
    if let Some(cached) = usage.get("cache_read_input_tokens").and_then(Value::as_f64)
        && !out.has_cached
    {
        out.cached = go_int(cached);
        out.has_cached = true;
    }
    Some(out)
}

/// Go `int(float64)` on 64-bit: truncation in range, `i64::MIN`
/// for NaN/out-of-range.
#[allow(clippy::cast_possible_truncation)]
fn go_int(value: f64) -> i64 {
    if value.is_nan()
        || value >= 9_223_372_036_854_775_808.0
        || value < -9_223_372_036_854_775_808.0
    {
        i64::MIN
    } else {
        value as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use router_core::config_store::{default_config, load_from_bytes};

    #[test]
    fn settings_view_has_no_key_material() {
        let (config, invalid) = load_from_bytes(Some(
            br#"{"kiloApiKey":"secret-key","localUpstreams":[{"name":"x","baseUrl":"http://127.0.0.1:1","apiKey":"local-secret"}]}"#,
        ));
        assert!(!invalid);
        let text = settings_view(&config).to_string();
        assert!(!text.contains("secret"), "{text}");
        assert!(!text.contains("kiloApiKey"), "{text}");
    }

    #[test]
    fn restart_required_order_and_body_default() {
        let saved = default_config();
        let mut running = saved.clone();
        running.port = 20128;
        running.max_body_bytes = 0; // defaults to the same body cap
        assert_eq!(restart_required(&saved, &running), ["port"]);
        running.security.mode = "strict".to_string();
        running.bind = "0.0.0.0".to_string();
        assert_eq!(
            restart_required(&saved, &running),
            ["security", "port", "bind"]
        );
    }

    #[test]
    fn relay_strict_locks_enabled_off() {
        let (config, _) = load_from_bytes(Some(br#"{"security":{"mode":"strict"}}"#));
        let view = relay_view(
            Some(br#"{"enabled":true,"url":"https://relay.example","relays":[{"url":"https://relay.example","label":"main"}]}"#),
            &config.security,
        );
        assert_eq!(view["enabled"], false);
        assert_eq!(view["locked"], true);
        assert_eq!(view["url"], "https://relay.example");
        assert_eq!(view["relays"][0]["label"], "main");
    }

    #[test]
    fn tail_lines_shapes() {
        assert_eq!(tail_lines(b"", false, 200), Vec::<String>::new());
        assert_eq!(tail_lines(b"a\nb\n", false, 200), ["a", "b"]);
        assert_eq!(tail_lines(b"a\nb", false, 1), ["b"]);
        assert_eq!(tail_lines(b"partial\nb\nc\n", true, 200), ["b", "c"]);
        assert_eq!(tail_lines(b"a\r\nb\r\n", false, 200), ["a\r", "b\r"]);
    }

    #[test]
    fn loopback_hosts() {
        for host in [
            "127.0.0.1",
            "127.5.0.9",
            "::1",
            "[::1]",
            "localhost",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in [
            "192.168.1.1",
            "0.0.0.0",
            "::",
            "example.com",
            "127.999.0.1",
            "",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }

    #[test]
    fn harness_and_usage() {
        assert_eq!(
            detect_harness(Some("My-Client"), Some("curl/8")),
            "my-client"
        );
        assert_eq!(detect_harness(Some("bad claim!"), Some("curl/8")), "curl");
        assert_eq!(detect_harness(None, Some("oh-my-pi/1.0")), "omp");
        assert_eq!(detect_harness(None, None), "gateway");
        let usage = extract_usage(&json!({
            "usage": {"prompt_tokens": 10, "completion_tokens": 3,
                      "prompt_tokens_details": {"cached_tokens": 4}}
        }))
        .expect("usage");
        assert_eq!((usage.input, usage.output, usage.cached), (10, 3, 4));
        assert!(extract_usage(&json!({"usage": {"prompt_tokens": 10}})).is_none());
    }

    #[test]
    fn query_first_value_wins() {
        assert_eq!(query_get(Some("window=7d&window=all"), "window"), "7d");
        assert_eq!(query_get(Some("limit=%32%35"), "limit"), "25");
        assert_eq!(query_get(Some("limit"), "limit"), "");
        assert_eq!(query_get(None, "limit"), "");
    }
}
