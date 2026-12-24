#![allow(clippy::result_large_err)] // WriteOutcome is the crate's shared core outcome
//! Outbound proxy pools and per-connection proxy assignment.
//!
//! Ports the [9router-go](https://github.com/danielekziomelek/9router-go) outbound proxy mechanism onto this
//! router's `config.json` state (`proxyPools` array +
//! `connectionState` overrides, no SQLite) and `wreq` HTTP
//! clients:
//!
//! - Pool CRUD + validation (`proxyUrl` / single-element `urls`,
//!   `type` `http|socks5`, scheme/type consistency, `noProxy`,
//!   `strictProxy`, `isActive`, `testStatus`), persisted through
//!   the same atomic `config.json` writer as other settings.
//! - Per-connection resolution: `connectionState.<lane>.proxyPoolId`
//!   (top-level or `providerSpecificData.proxyPoolId`, plus the
//!   `providerStrategies.<provider>.proxyPoolId` pin) wins over the
//!   legacy `connectionProxyEnabled` + `connectionProxyUrl` pair,
//!   which wins over ambient environment proxies.
//! - `noProxy` matching follows Go's `ShouldBypassNoProxy`:
//!   comma-separated, case-insensitive host suffixes, `*` bypasses
//!   everything, `.example.com` and `example.com` both match
//!   `example.com` and `*.example.com`.
//! - Strictness invariant: an operator-assigned pool or legacy
//!   proxy NEVER silently replays a failed request direct. Direct
//!   fallback is only reachable for ambient env proxies or a
//!   `noProxy` match. `strictProxy` additionally fails closed
//!   when no usable proxy is available.
//! - Pool URL rotation: per-pool atomic round-robin cursor with
//!   per-turn refused URLs and per-`(provider, proxy)` cooldowns
//!   (5 min default; `Retry-After` on OpenCode free-tier refusals).
//! - Probes: `POST /api/proxy-pools/{id}/test` probes
//!   `https://www.google.com/generate_204` then
//!   `https://cloudflare.com/cdn-cgi/trace` (5s timeout, `<400`
//!   passes); `POST /api/settings/proxy-test` probes a supplied
//!   `proxyUrl` with `HEAD` (`200..299` passes). A failed pool
//!   test persists `testStatus:"failed"` and sets `isActive:false`,
//!   matching 9router-go.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde_json::{Map, Value, json};
use wreq::Uri;

use crate::dashboard_api::{format_rfc3339, parse_media_bool};
use crate::dashboard_writes::WriteOutcome;
use router_providers::zen_identity::now_ms;

/// Pool types accepted by 9router-go's pool CRUD.
const POOL_TYPES: [&str; 6] = ["http", "socks5", "vercel", "cloudflare", "deno", "netlify"];
/// Default primary/secondary probe URLs (9router-go routes.go).
pub const PRIMARY_PROBE_URL: &str = "https://www.google.com/generate_204";
pub const SECONDARY_PROBE_URL: &str = "https://cloudflare.com/cdn-cgi/trace";
/// Default ad-hoc proxy-test target (`settings.go`).
pub const DEFAULT_PROXY_TEST_URL: &str = "https://google.com/";
/// Default dead-proxy cooldown when no `Retry-After` applies.
const DEFAULT_PROXY_COOLDOWN_MS: i64 = 5 * 60 * 1000;
/// Cap on `Retry-After`-driven proxy cooldowns (6h, Go parity).
const MAX_PROXY_COOLDOWN_MS: i64 = 6 * 60 * 60 * 1000;
// ---------- URL helpers (no extra URL crate needed) ----------

/// Minimal parsed-URL view: scheme, userinfo, host, port, path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyUrlParts {
    pub scheme: String,
    pub host: String,
    pub authority_host_port: String,
    pub path: String,
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        "socks5" | "socks5h" => Some(1080),
        _ => None,
    }
}

/// Parse an absolute URL into scheme / host / authority / path.
/// Rejects missing scheme or host and malformed ports.
#[must_use]
pub fn parse_url_parts(raw: &str) -> Option<ProxyUrlParts> {
    let text = raw.trim();
    let (scheme_raw, rest) = text.split_once("://")?;
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme.is_empty()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-')
    {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let after = &rest[authority_end..];
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if host_port.is_empty() {
        return None;
    }
    let (host, port) = if let Some(v6) = host_port.strip_prefix('[') {
        let close = v6.find(']')?;
        let host = &v6[..close];
        if host.is_empty() {
            return None;
        }
        let tail = &v6[close + 1..];
        let port = if tail.is_empty() {
            default_port(&scheme)
        } else {
            Some(tail.strip_prefix(':')?.parse::<u16>().ok()?)
        };
        (host.to_ascii_lowercase(), port)
    } else {
        let (h, p) = match host_port.rsplit_once(':') {
            Some((h, port_text)) if !h.contains(':') => {
                if port_text.is_empty() {
                    return None;
                }
                (h, Some(port_text.parse::<u16>().ok()?))
            }
            _ => (host_port, default_port(&scheme)),
        };
        if h.is_empty() || h.contains(char::is_whitespace) {
            return None;
        }
        (h.to_ascii_lowercase(), p)
    };
    let port = port?;
    let authority_host_port = format!("{host}:{port}");
    let path = if after.starts_with('/') {
        after.split(['?', '#']).next().unwrap_or("").to_string()
    } else {
        String::new()
    };
    Some(ProxyUrlParts {
        scheme,
        host,
        authority_host_port,
        path,
    })
}

/// Go `ProxyURLDialable`: http, https, socks5, socks5h.
#[must_use]
pub fn is_dialable_scheme(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "socks5" | "socks5h")
}

fn is_relay_type(pool_type: &str) -> bool {
    matches!(pool_type, "vercel" | "cloudflare" | "deno" | "netlify")
}

fn valid_pool_type(pool_type: &str) -> bool {
    POOL_TYPES.contains(&pool_type)
}

/// Go `IsEdgeRelayURL`: edge relay hosting suffixes.
#[must_use]
pub fn is_edge_relay_url(raw: &str) -> bool {
    let Some(parts) = parse_url_parts(raw) else {
        return false;
    };
    let suffix_hit = ["vercel.app", "workers.dev", "deno.dev", "netlify.app"]
        .iter()
        .any(|suffix| parts.host == *suffix || parts.host.ends_with(&format!(".{suffix}")));
    suffix_hit
        || parts
            .path
            .to_ascii_lowercase()
            .ends_with("/.netlify/functions/relay")
}

fn is_edge_relay_pool(pool: &Map<String, Value>) -> bool {
    let pool_type = pool.get("type").and_then(Value::as_str).unwrap_or("");
    if is_relay_type(pool_type) {
        return true;
    }
    (pool_type == "http" || pool_type.is_empty())
        && pool_urls(pool).iter().any(|u| is_edge_relay_url(u))
}

/// `ShouldBypassNoProxy` parity: case-insensitive comma-separated
/// suffixes; `*` bypasses all; `.example.com` and `example.com`
/// match the apex and subdomains. Compares host without port.
#[must_use]
pub fn should_bypass_no_proxy(target_url: &str, no_proxy: &str) -> bool {
    let Some(parts) = parse_url_parts(target_url) else {
        return false;
    };
    let host = parts.host.trim_end_matches('.');
    for entry in no_proxy.split(',') {
        let token = entry.trim().to_ascii_lowercase();
        if token.is_empty() {
            continue;
        }
        if token == "*" {
            return true;
        }
        // Strip an optional scheme or :port suffix on the pattern.
        let pattern = token
            .split_once("://")
            .map_or(token.as_str(), |(_, rest)| rest);
        let pattern = pattern.split('/').next().unwrap_or(pattern);
        let bare = pattern.trim_start_matches('.').trim_end_matches('.');
        if bare.is_empty() {
            continue;
        }
        // A `:port` on the pattern is ignored, as in Go's
        // strings.HasSuffix comparison against Hostname().
        let bare = bare.split(':').next().unwrap_or(bare);
        if host == bare || host.ends_with(&format!(".{bare}")) {
            return true;
        }
    }
    false
}

// ---------- Pool model + persistence over raw config ----------

/// Pool URLs: `urls` non-empty strings take precedence, else `proxyUrl`.
#[must_use]
pub fn pool_urls(pool: &Map<String, Value>) -> Vec<String> {
    let from_urls: Vec<String> = pool
        .get("urls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if !from_urls.is_empty() {
        return from_urls;
    }
    pool.get("proxyUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(Vec::new, |s| vec![s.to_string()])
}

/// Read the persisted pool array from `raw.proxyPools`.
#[must_use]
pub fn list_pools(raw: &Map<String, Value>) -> Vec<Map<String, Value>> {
    raw.get("proxyPools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .cloned()
        .collect()
}

fn write_pools(raw: &mut Map<String, Value>, pools: Vec<Map<String, Value>>) {
    raw.insert(
        "proxyPools".to_string(),
        Value::Array(pools.into_iter().map(Value::Object).collect()),
    );
}

fn pool_id(pool: &Map<String, Value>) -> &str {
    pool.get("id").and_then(Value::as_str).unwrap_or("")
}

fn pool_active(pool: &Map<String, Value>) -> bool {
    pool.get("isActive")
        .and_then(parse_media_bool)
        .unwrap_or(true)
}

fn find_pool<'a>(pools: &'a [Map<String, Value>], id: &str) -> Option<&'a Map<String, Value>> {
    pools.iter().find(|p| pool_id(p) == id)
}

/// Effective `strictProxy` for a pool (default false).
#[must_use]
pub fn pool_strict_proxy(pool: &Map<String, Value>) -> bool {
    pool.get("strictProxy")
        .and_then(parse_media_bool)
        .unwrap_or(false)
}

/// Effective `noProxy` for a pool.
#[must_use]
pub fn pool_no_proxy(pool: &Map<String, Value>) -> String {
    pool.get("noProxy")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

fn bound_connection_count(raw: &Map<String, Value>, pool_id: &str) -> usize {
    let mut count = 0;
    if let Some(state) = raw.get("connectionState").and_then(Value::as_object) {
        for entry in state.values().filter_map(Value::as_object) {
            if bound_pool_id_from_entry(entry) == pool_id {
                count += 1;
            }
        }
    }
    if let Some(strategies) = raw.get("providerStrategies").and_then(Value::as_object) {
        for strategy in strategies.values().filter_map(Value::as_object) {
            if strategy.get("proxyPoolId").and_then(Value::as_str) == Some(pool_id) {
                count += 1;
            }
        }
    }
    count
}

fn bound_pool_id_from_entry(entry: &Map<String, Value>) -> String {
    let clean = |v: Option<&Value>| -> String {
        v.and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "__none__")
            .unwrap_or("")
            .to_string()
    };
    let top = clean(entry.get("proxyPoolId"));
    if !top.is_empty() {
        return top;
    }
    clean(
        entry
            .get("providerSpecificData")
            .and_then(Value::as_object)
            .and_then(|psd| psd.get("proxyPoolId")),
    )
}

/// Public pool row: persisted fields plus `boundConnectionCount`.
fn pool_view(raw: &Map<String, Value>, pool: &Map<String, Value>) -> Value {
    let mut view = pool.clone();
    view.insert(
        "boundConnectionCount".to_string(),
        json!(bound_connection_count(raw, pool_id(pool))),
    );
    Value::Object(view)
}

/// `GET /api/proxy-pools` body.
#[must_use]
pub fn proxy_pools_view(raw: &Map<String, Value>) -> Value {
    let pools = list_pools(raw);
    json!({
        "proxyPools": pools.iter().map(|p| pool_view(raw, p)).collect::<Vec<_>>(),
    })
}

fn validation_error(field: &str, reason: &str) -> WriteOutcome {
    let message = if field.is_empty() {
        reason.to_string()
    } else {
        format!("{field}: {reason}")
    };
    let mut err = Map::from_iter([
        ("message".to_string(), json!(message)),
        ("type".to_string(), json!("invalid_request_error")),
        ("code".to_string(), json!("bad_request")),
        ("reason".to_string(), json!(reason)),
    ]);
    if !field.is_empty() {
        err.insert("field".to_string(), json!(field));
    }
    WriteOutcome {
        status: 400,
        body: json!({ "error": Value::Object(err) }),
        raw: None,
    }
}

fn pool_error(status: u16, message: &str) -> WriteOutcome {
    let (typ, code) = match status {
        400 => ("invalid_request_error", "bad_request"),
        404 => ("invalid_request_error", "not_found"),
        409 => ("invalid_request_error", "conflict"),
        _ => ("server_error", "internal_server_error"),
    };
    WriteOutcome {
        status,
        body: json!({ "error": { "message": message, "type": typ, "code": code } }),
        raw: None,
    }
}

fn ok_json(body: Value, raw: Map<String, Value>) -> WriteOutcome {
    WriteOutcome {
        status: 200,
        body,
        raw: Some(raw),
    }
}

struct ParsedProxyUrl {
    url: String,
    scheme: String,
}

fn parse_proxy_url_field(
    raw_url: &str,
    pool_type: &str,
    field: &str,
) -> Result<ParsedProxyUrl, WriteOutcome> {
    let Some(parts) = parse_url_parts(raw_url) else {
        return Err(validation_error(
            field,
            "must be a valid URL with scheme and host (e.g. http://host:port or socks5://host:port)",
        ));
    };
    if is_relay_type(pool_type) {
        if parts.scheme != "http" && parts.scheme != "https" {
            return Err(validation_error(
                field,
                &format!(
                    "relay type \"{pool_type}\" requires an http or https URL, got scheme {:?}",
                    parts.scheme
                ),
            ));
        }
    } else if pool_type == "socks5" {
        if parts.scheme != "socks5" && parts.scheme != "socks5h" {
            return Err(validation_error(
                field,
                &format!(
                    "type \"socks5\" requires a socks5 or socks5h URL, got scheme {:?}",
                    parts.scheme
                ),
            ));
        }
    } else if !is_dialable_scheme(&parts.scheme) {
        return Err(validation_error(
            field,
            &format!(
                "unsupported proxy scheme {:?}; expected http, https, socks5, or socks5h",
                parts.scheme
            ),
        ));
    }
    Ok(ParsedProxyUrl {
        url: raw_url.trim().to_string(),
        scheme: parts.scheme,
    })
}

fn parse_typed_string<'a>(
    payload: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, WriteOutcome> {
    match payload.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(validation_error(key, "must be a string")),
    }
}

fn parse_typed_bool(payload: &Map<String, Value>, key: &str) -> Result<Option<bool>, WriteOutcome> {
    match payload.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => parse_media_bool(v)
            .map(Some)
            .ok_or_else(|| validation_error(key, "must be a boolean")),
    }
}

fn resolve_single_pool_url(
    proxy_url: Option<&str>,
    urls: Option<&[Value]>,
) -> Result<String, WriteOutcome> {
    let mut resolved = proxy_url.unwrap_or("").trim().to_string();
    if let Some(list) = urls {
        for (idx, item) in list.iter().enumerate() {
            if item.as_str().map_or("", str::trim).is_empty() {
                return Err(validation_error(
                    &format!("urls[{idx}]"),
                    "must be a non-empty proxy URL",
                ));
            }
        }
        if list.len() > 1 {
            return Err(validation_error(
                "urls",
                "only a single proxy URL is supported per pool; use proxyUrl",
            ));
        }
        if let Some(one) = list.first().and_then(Value::as_str) {
            let trimmed = one.trim();
            if resolved.is_empty() {
                resolved = trimmed.to_string();
            } else if resolved != trimmed {
                return Err(validation_error(
                    "urls",
                    "conflicts with proxyUrl; provide either proxyUrl or matching urls",
                ));
            }
        }
    }
    Ok(resolved)
}

fn mint_pool_id() -> String {
    // 16 hex-ish chars per group (32 total) without pulling in a
    // rand dependency: hash high-resolution time + pid + counter.
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seed = format!("{}:{nanos}:{n}:{}", std::process::id(), now_millis_u64());
    router_core::sha256::sha256_hex(seed.as_bytes())[..32].to_string()
}

fn now_millis_u64() -> u64 {
    u64::try_from(now_ms()).unwrap_or(0)
}

fn now_secs_rfc3339(now_ms: i64) -> String {
    // Go's time.RFC3339 has second precision.
    let ms = now_ms - now_ms.rem_euclid(1000);
    format_rfc3339(ms)
}

fn parse_urls_field(payload: &Map<String, Value>) -> Result<Option<Vec<Value>>, WriteOutcome> {
    match payload.get("urls") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(list)) => Ok(Some(list.clone())),
        Some(_) => Err(validation_error("urls", "must be an array of strings")),
    }
}

/// `POST /api/proxy-pools`.
#[allow(clippy::too_many_lines)]
pub fn proxy_pool_create(raw: &Map<String, Value>, body: &str, now_ms: i64) -> WriteOutcome {
    if !body.trim().is_empty()
        && body.trim() != "null"
        && serde_json::from_str::<Value>(body).map_or(true, |v| !v.is_object())
    {
        return validation_error("", "request body must be a JSON object");
    }
    let payload: Map<String, Value> = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let (proxy_url_opt, type_opt, name_opt, no_proxy_opt, strict_opt, active_opt, urls_opt) = (
        match parse_typed_string(&payload, "proxyUrl") {
            Ok(v) => v,
            Err(e) => return e,
        },
        match parse_typed_string(&payload, "type") {
            Ok(v) => v,
            Err(e) => return e,
        },
        match parse_typed_string(&payload, "name") {
            Ok(v) => v,
            Err(e) => return e,
        },
        match parse_typed_string(&payload, "noProxy") {
            Ok(v) => v,
            Err(e) => return e,
        },
        match parse_typed_bool(&payload, "strictProxy") {
            Ok(v) => v,
            Err(e) => return e,
        },
        match parse_typed_bool(&payload, "isActive") {
            Ok(v) => v,
            Err(e) => return e,
        },
        match parse_urls_field(&payload) {
            Ok(v) => v,
            Err(e) => return e,
        },
    );
    let proxy_url = match resolve_single_pool_url(proxy_url_opt, urls_opt.as_deref()) {
        Ok(u) => u,
        Err(e) => return e,
    };
    if proxy_url.is_empty() {
        return validation_error("proxyUrl", "is required");
    }
    let mut pool_type = type_opt.unwrap_or("").trim().to_ascii_lowercase();
    if !pool_type.is_empty() && !valid_pool_type(&pool_type) {
        return validation_error(
            "type",
            &format!("must be one of: {}", POOL_TYPES.join(", ")),
        );
    }
    let url_field = if proxy_url_opt.map_or("", str::trim).is_empty()
        && urls_opt.as_ref().is_some_and(|u| u.len() == 1)
    {
        "urls[0]"
    } else {
        "proxyUrl"
    };
    let parsed = match parse_proxy_url_field(&proxy_url, &pool_type, url_field) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if pool_type.is_empty() {
        pool_type = if matches!(parsed.scheme.as_str(), "socks5" | "socks5h") {
            "socks5".to_string()
        } else {
            "http".to_string()
        };
    }
    let name = name_opt
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or("Proxy Pool");
    let now = now_secs_rfc3339(now_ms);
    let pool = Map::from_iter([
        ("id".to_string(), json!(mint_pool_id())),
        ("name".to_string(), json!(name)),
        ("proxyUrl".to_string(), json!(proxy_url)),
        (
            "noProxy".to_string(),
            json!(no_proxy_opt.unwrap_or("").trim()),
        ),
        ("type".to_string(), json!(pool_type)),
        (
            "strictProxy".to_string(),
            json!(strict_opt.unwrap_or(false)),
        ),
        ("isActive".to_string(), json!(active_opt.unwrap_or(true))),
        ("testStatus".to_string(), json!("unknown")),
        ("lastTestedAt".to_string(), Value::Null),
        ("lastError".to_string(), Value::Null),
        ("createdAt".to_string(), json!(now)),
        ("updatedAt".to_string(), json!(now)),
    ]);
    let mut next = raw.clone();
    let mut pools = list_pools(&next);
    pools.push(pool.clone());
    write_pools(&mut next, pools);
    ok_json(Value::Object(pool), next)
}

/// `PUT /api/proxy-pools/{id}`.
#[allow(clippy::too_many_lines)]
pub fn proxy_pool_update(
    raw: &Map<String, Value>,
    id: &str,
    body: &str,
    now_ms: i64,
) -> WriteOutcome {
    let payload: Map<String, Value> = match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(map)) => map,
        Ok(Value::Null) if body.trim() == "null" => Map::new(),
        _ => return validation_error("", "request body must be a JSON object"),
    };
    let mut pools = list_pools(raw);
    let Some(idx) = pools.iter().position(|p| pool_id(p) == id) else {
        return pool_error(404, "proxy pool not found");
    };
    let mut existing = pools[idx].clone();
    if let Ok(Some(name)) = parse_typed_string(&payload, "name") {
        if name.trim().is_empty() {
            return validation_error("name", "must not be empty");
        }
        existing.insert("name".to_string(), json!(name.trim()));
    } else if payload.contains_key("name") && !payload["name"].is_null() {
        return validation_error("name", "must be a string");
    }
    let type_opt = match parse_typed_string(&payload, "type") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut effective_type = existing
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if let Some(ty) = type_opt {
        let ty = ty.trim().to_ascii_lowercase();
        if !valid_pool_type(&ty) {
            return validation_error(
                "type",
                &format!("must be one of: {}", POOL_TYPES.join(", ")),
            );
        }
        effective_type.clone_from(&ty);
        existing.insert("type".to_string(), json!(ty));
    }
    let proxy_url_opt = match parse_typed_string(&payload, "proxyUrl") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let urls_opt = match parse_urls_field(&payload) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if proxy_url_opt.is_some() || urls_opt.is_some() {
        let p_url = proxy_url_opt.unwrap_or("").trim();
        if proxy_url_opt.is_some() && p_url.is_empty() {
            return validation_error("proxyUrl", "must not be empty");
        }
        if urls_opt.as_ref().is_some_and(Vec::is_empty) {
            return validation_error("urls", "must contain a proxy URL");
        }
        let resolved = match resolve_single_pool_url(
            if proxy_url_opt.is_some() {
                Some(p_url)
            } else {
                None
            },
            urls_opt.as_deref(),
        ) {
            Ok(u) => u,
            Err(e) => return e,
        };
        let url_field = if proxy_url_opt.is_some() {
            "proxyUrl"
        } else {
            "urls[0]"
        };
        let parsed = match parse_proxy_url_field(&resolved, &effective_type, url_field) {
            Ok(p) => p,
            Err(e) => return e,
        };
        existing.insert("proxyUrl".to_string(), json!(parsed.url));
        existing.remove("urls");
    } else if type_opt.is_some() {
        let existing_url = pool_urls(&existing).into_iter().next().unwrap_or_default();
        if !existing_url.is_empty()
            && parse_proxy_url_field(&existing_url, &effective_type, "type").is_err()
        {
            return validation_error(
                "type",
                &format!("incompatible with existing proxyUrl {existing_url}"),
            );
        }
    }
    match parse_typed_string(&payload, "noProxy") {
        Ok(Some(v)) => {
            existing.insert("noProxy".to_string(), json!(v.trim()));
        }
        Ok(None) => {}
        Err(e) => return e,
    }
    match parse_typed_bool(&payload, "isActive") {
        Ok(Some(v)) => {
            existing.insert("isActive".to_string(), json!(v));
        }
        Ok(None) => {}
        Err(e) => return e,
    }
    match parse_typed_bool(&payload, "strictProxy") {
        Ok(Some(v)) => {
            existing.insert("strictProxy".to_string(), json!(v));
        }
        Ok(None) => {}
        Err(e) => return e,
    }
    existing.insert("updatedAt".to_string(), json!(now_secs_rfc3339(now_ms)));
    pools[idx] = existing;
    let mut next = raw.clone();
    write_pools(&mut next, pools);
    ok_json(json!({ "success": true }), next)
}

/// `DELETE /api/proxy-pools/{id}` (409 while bound).
pub fn proxy_pool_delete(raw: &Map<String, Value>, id: &str, now_ms: i64) -> WriteOutcome {
    let pools = list_pools(raw);
    if find_pool(&pools, id).is_none() {
        return pool_error(404, "proxy pool not found");
    }
    let bound = bound_connection_count(raw, id);
    if bound > 0 {
        return WriteOutcome {
            status: 409,
            body: json!({
                "error": "Proxy pool is currently in use",
                "boundConnectionCount": bound,
            }),
            raw: None,
        };
    }
    let remaining: Vec<Map<String, Value>> =
        pools.into_iter().filter(|p| pool_id(p) != id).collect();
    let mut next = raw.clone();
    write_pools(&mut next, remaining);
    let _ = now_ms;
    ok_json(json!({ "success": true }), next)
}

/// Apply a probe result to a pool: persists `testStatus`,
/// `lastTestedAt`, `lastError`, `latency`, and drops `isActive` to
/// `false` on failure (9router-go `persistProxyPoolHealth`).
pub fn proxy_pool_apply_health(
    raw: &Map<String, Value>,
    id: &str,
    ok: bool,
    latency_ms: i64,
    error: &str,
    now_ms: i64,
) -> Option<Map<String, Value>> {
    let mut pools = list_pools(raw);
    let idx = pools.iter().position(|p| pool_id(p) == id)?;
    let pool = &mut pools[idx];
    pool.insert(
        "testStatus".to_string(),
        json!(if ok { "passed" } else { "failed" }),
    );
    pool.insert("lastTestedAt".to_string(), json!(now_secs_rfc3339(now_ms)));
    pool.insert(
        "lastError".to_string(),
        if ok { Value::Null } else { json!(error) },
    );
    pool.insert(
        "latency".to_string(),
        json!(if ok { latency_ms } else { 0 }),
    );
    if !ok {
        pool.insert("isActive".to_string(), json!(false));
    }
    pool.insert("updatedAt".to_string(), json!(now_secs_rfc3339(now_ms)));
    let mut next = raw.clone();
    write_pools(&mut next, pools);
    Some(next)
}

// ---------- Connection proxy state + resolution ----------

/// Per-connection proxy overrides as stored in `connectionState`.
/// Fields mirror Go's `ConnectionData` JSON keys.
#[allow(clippy::too_many_lines)] // field sequence mirrors Go handler
pub fn connection_update_with_pools(
    raw: &Map<String, Value>,
    id: &str,
    body: &str,
) -> WriteOutcome {
    let outcome = crate::dashboard_stub::connection_update(raw, id, body);
    if outcome.status != 200 {
        return outcome;
    }
    let Ok(Value::Object(payload)) = serde_json::from_str::<Value>(body) else {
        return outcome;
    };
    let mut next = outcome.raw.clone().unwrap_or_else(|| raw.clone());
    // Gather proxy fields from top level and providerSpecificData.
    let psd = payload
        .get("providerSpecificData")
        .and_then(Value::as_object);
    let pick_str = |key: &str| -> Option<String> {
        match payload.get(key).or_else(|| psd.and_then(|m| m.get(key))) {
            Some(Value::String(s)) => Some(s.clone()),
            _ => None,
        }
    };
    let pool_id_val: Option<Option<String>> = match payload
        .get("proxyPoolId")
        .or_else(|| psd.and_then(|m| m.get("proxyPoolId")))
    {
        Some(Value::Null) => Some(None),
        Some(Value::String(s)) if s.trim().is_empty() || s.trim() == "__none__" => Some(None),
        Some(Value::String(s)) => Some(Some(s.trim().to_string())),
        Some(_) => {
            return crate::dashboard_writes::error(400, "proxyPoolId must be a string or null");
        }
        None => None,
    };
    if let Some(Some(pid)) = &pool_id_val
        && find_pool(&list_pools(raw), pid).is_none()
    {
        return crate::dashboard_writes::error(400, "Proxy pool not found");
    }
    let legacy_enabled = match payload
        .get("connectionProxyEnabled")
        .or_else(|| psd.and_then(|m| m.get("connectionProxyEnabled")))
    {
        Some(v) => parse_media_bool(v),
        None => None,
    };
    let legacy_url = pick_str("connectionProxyUrl");
    let legacy_no_proxy = pick_str("connectionNoProxy");
    let strict = match payload
        .get("strictProxy")
        .or_else(|| psd.and_then(|m| m.get("strictProxy")))
    {
        Some(v) => parse_media_bool(v),
        None => None,
    };

    if pool_id_val.is_none()
        && legacy_enabled.is_none()
        && legacy_url.is_none()
        && legacy_no_proxy.is_none()
        && strict.is_none()
    {
        return outcome;
    }

    let state = next
        .entry("connectionState".to_string())
        .or_insert_with(|| json!({}));
    if !state.is_object() {
        *state = Value::Object(Map::new());
    }
    let entry = state
        .as_object_mut()
        .expect("object")
        .entry(id.to_string())
        .or_insert_with(|| json!({}));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    let entry = entry.as_object_mut().expect("object");
    match &pool_id_val {
        Some(Some(pid)) => {
            entry.insert("proxyPoolId".to_string(), json!(pid));
        }
        Some(None) => {
            entry.insert("proxyPoolId".to_string(), Value::Null);
            entry.remove("proxyPoolId");
        }
        None => {}
    }
    if let Some(enabled) = legacy_enabled {
        entry.insert("connectionProxyEnabled".to_string(), json!(enabled));
    }
    if let Some(url) = legacy_url {
        entry.insert("connectionProxyUrl".to_string(), json!(url.trim()));
    }
    if let Some(np) = legacy_no_proxy {
        entry.insert("connectionNoProxy".to_string(), json!(np.trim()));
    }
    if let Some(strict) = strict {
        entry.insert("strictProxy".to_string(), json!(strict));
    }

    // Keep `connectionState` mirroring the legacy response status.
    if outcome.body.get("status").is_some() && outcome.body.get("isActive").is_some() {
        let mut body = outcome.body;
        body["status"] = json!("ok");
        ok_json(body, next)
    } else {
        ok_json(outcome.body, next)
    }
}

/// Resolved egress choice for one upstream request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyEgress {
    /// Ambient environment proxy (or direct when env unset).
    Ambient,
    /// Genuinely direct (used for ambient proxy fallback).
    Direct,
    /// Fixed operator-assigned proxy URL; never silently goes direct.
    Proxy {
        url: String,
        pool_id: Option<String>,
        no_proxy: String,
    },
}

/// Per-`(provider, proxy)` cooldowns (in-memory, Go parity).
#[derive(Default)]
pub struct ProxyCooldowns {
    entries: HashMap<String, i64>,
}

impl ProxyCooldowns {
    fn key(source: &str, proxy_url: &str) -> String {
        format!("{source}\x00{proxy_url}")
    }

    pub fn is_cooling(&self, source: &str, proxy_url: &str, now_ms: i64) -> bool {
        self.entries
            .get(&Self::key(source, proxy_url))
            .is_some_and(|until| *until > now_ms)
    }

    pub fn park(&mut self, source: &str, proxy_url: &str, duration_ms: i64, now_ms: i64) {
        let bounded = duration_ms.clamp(1000, MAX_PROXY_COOLDOWN_MS);
        let until = now_ms.saturating_add(bounded);
        let key = Self::key(source, proxy_url);
        if self.entries.get(&key).is_none_or(|prev| *prev < until) {
            self.entries.insert(key, until);
        }
    }
}

/// Round-robin cursors + cooldown map shared across requests.
#[derive(Default)]
pub struct ProxyRuntime {
    rr: HashMap<String, u64>,
    pool_cursors: HashMap<String, u64>,
    cooldowns: ProxyCooldowns,
}

impl ProxyRuntime {
    fn next_index(&mut self, pool_id: &str) -> usize {
        let slot = self.rr.entry(pool_id.to_string()).or_insert(0);
        *slot = slot.wrapping_add(1);
        usize::try_from(slot.wrapping_sub(1)).unwrap_or(0)
    }

    fn next_pool_cursor(&mut self, source: &str) -> u64 {
        let slot = self.pool_cursors.entry(source.to_string()).or_insert(0);
        *slot = slot.wrapping_add(1);
        slot.wrapping_sub(1)
    }

    pub fn cooldowns_mut(&mut self) -> &mut ProxyCooldowns {
        &mut self.cooldowns
    }
}

/// Outcome of resolving which egress a connection/lane should use.
#[derive(Debug, Clone)]
pub enum ProxyPlan {
    /// No proxy assigned (ambient client is used). `strict` is set
    /// when `strictProxy=true` was requested with no usable proxy.
    Ambient { strict: bool },
    /// Use a fixed proxy URL (never replay direct on failure).
    Assigned {
        url: String,
        pool_id: Option<String>,
        no_proxy: String,
        strict: bool,
    },
    /// Hard refusal — return this error to the caller (e.g. an
    /// inactive/missing assigned pool or strictProxy without proxy).
    Fail(String),
}

fn lane_connection_entry<'a>(
    raw: &'a Map<String, Value>,
    source: &str,
) -> Option<&'a Map<String, Value>> {
    let lane_id = match source {
        "kilo" | "kilocode" => "kilocode",
        _ => "opencode",
    };
    raw.get("connectionState")
        .and_then(Value::as_object)
        .and_then(|all| all.get(lane_id))
        .and_then(Value::as_object)
}

fn provider_strategy_entry<'a>(
    raw: &'a Map<String, Value>,
    source: &str,
) -> Option<&'a Map<String, Value>> {
    let provider = if source == "kilo" || source == "kilocode" {
        "kilocode"
    } else {
        "opencode"
    };
    raw.get("providerStrategies")
        .and_then(Value::as_object)
        .and_then(|all| all.get(provider))
        .and_then(Value::as_object)
}

fn provider_strategy_pool(raw: &Map<String, Value>, source: &str) -> String {
    provider_strategy_entry(raw, source)
        .and_then(|s| s.get("proxyPoolId"))
        .and_then(Value::as_str)
        .map_or("", str::trim)
        .to_string()
}

/// Pool rotation strategy configured on the provider card
/// (`rotateStrategy` or `proxyRotateStrategy` = `round-robin`/`random`).
fn provider_pool_rotation(raw: &Map<String, Value>, source: &str) -> Option<&'static str> {
    let s = provider_strategy_entry(raw, source)?;
    for key in ["proxyRotateStrategy", "rotateStrategy"] {
        if let Some(v) = s.get(key).and_then(Value::as_str) {
            match v.trim().to_ascii_lowercase().as_str() {
                "round-robin" => return Some("round-robin"),
                "random" => return Some("random"),
                _ => {}
            }
        }
    }
    None
}

/// Pick a proxy URL from `urls` skipping refused and cooling ones.
fn pick_pool_url(
    runtime: &mut ProxyRuntime,
    pool_id: &str,
    urls: &[String],
    source: &str,
    refused: &BTreeSet<String>,
    now_ms: i64,
) -> Option<String> {
    if urls.is_empty() {
        return None;
    }
    let n = urls.len();
    // Two passes like Go: pass 1 skips turn-refused AND cooling;
    // pass 2 skips only turn-refused.
    for skip_cooling in [true, false] {
        let start = runtime.next_index(pool_id) % n;
        for offset in 0..n {
            let idx = (start + offset) % n;
            let candidate = &urls[idx];
            if refused.contains(candidate) {
                continue;
            }
            if skip_cooling && runtime.cooldowns.is_cooling(source, candidate, now_ms) {
                continue;
            }
            return Some(candidate.clone());
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn resolve_rotating_pool_plan(
    pools: &[Map<String, Value>],
    runtime: &mut ProxyRuntime,
    source: &str,
    target_url: &str,
    rotation: &str,
    refused: &BTreeSet<String>,
    now_ms: i64,
) -> ProxyPlan {
    let active: Vec<&Map<String, Value>> = pools
        .iter()
        .filter(|p| pool_active(p) && !pool_urls(p).is_empty())
        .collect();
    if active.is_empty() {
        return ProxyPlan::Fail("no active proxy pools available for rotation".to_string());
    }
    let usable_for = |pool: &Map<String, Value>| -> bool {
        let urls = pool_urls(pool);
        let no_proxy = pool_no_proxy(pool);
        if should_bypass_no_proxy(target_url, &no_proxy) {
            return true;
        }
        urls.iter().any(|u| {
            !refused.contains(u)
                && !runtime.cooldowns.is_cooling(source, u, now_ms)
                && parse_proxy_url_field(u, "", "proxyUrl").is_ok()
        })
    };

    // Random rotation: pick among fresh (non-cooling) active pools first.
    if rotation == "random" {
        let fresh: Vec<usize> = active
            .iter()
            .enumerate()
            .filter(|(_, p)| usable_for(p))
            .map(|(i, _)| i)
            .collect();
        if fresh.is_empty() {
            return ProxyPlan::Fail("all active proxy pools are cooling or refused".to_string());
        }
        // Deterministic entropy without rand crate: mix now_ms and counter.
        let seed = runtime.next_pool_cursor(source)
            ^ (u64::try_from(now_ms).unwrap_or(0) * 6_364_136_223_846_793_005);
        let pick =
            fresh[usize::try_from(seed % u64::try_from(fresh.len()).unwrap_or(1)).unwrap_or(0)];
        return resolve_pool_plan_for(active[pick], runtime, source, target_url, refused, now_ms);
    }

    // Round-robin over the stable active-pool list (Go's atomic cursor scan):
    // pass 1 skips pools with no fresh URLs; pass 2 picks any unexcluded pool.
    let n = active.len();
    let start = usize::try_from(runtime.next_pool_cursor(source)).unwrap_or(0) % n;
    for skip_cooling in [true, false] {
        for offset in 0..n {
            let pool = active[(start + offset) % n];
            let urls = pool_urls(pool);
            let no_proxy = pool_no_proxy(pool);
            if should_bypass_no_proxy(target_url, &no_proxy) {
                return ProxyPlan::Ambient { strict: false };
            }
            let has_candidate = urls.iter().any(|u| {
                !refused.contains(u)
                    && (!skip_cooling || !runtime.cooldowns.is_cooling(source, u, now_ms))
            });
            if has_candidate {
                return resolve_pool_plan_for(pool, runtime, source, target_url, refused, now_ms);
            }
        }
    }
    ProxyPlan::Fail("all active proxy pools are cooling down or refused".to_string())
}

fn resolve_pool_plan_for(
    pool: &Map<String, Value>,
    runtime: &mut ProxyRuntime,
    source: &str,
    target_url: &str,
    refused: &BTreeSet<String>,
    now_ms: i64,
) -> ProxyPlan {
    let pool_id = pool_id(pool).to_string();
    let urls = pool_urls(pool);
    let no_proxy = pool_no_proxy(pool);
    let strict = pool_strict_proxy(pool);
    let Some(chosen) = pick_pool_url(runtime, &pool_id, &urls, source, refused, now_ms) else {
        return ProxyPlan::Fail(format!(
            "all proxies in pool {pool_id} are cooling down or refused"
        ));
    };
    if should_bypass_no_proxy(target_url, &no_proxy) {
        return ProxyPlan::Ambient { strict: false };
    }
    if parse_proxy_url_field(&chosen, "", "proxyUrl").is_err() {
        return ProxyPlan::Fail(format!("invalid proxy URL in pool {pool_id}"));
    }
    ProxyPlan::Assigned {
        url: chosen,
        pool_id: Some(pool_id),
        no_proxy,
        strict,
    }
}

/// Resolve the egress plan for an upstream call of `source`
/// (`"zen"` or `"kilo"`), with `refused` URLs excluded this turn.
#[allow(clippy::too_many_lines)]
pub fn resolve_proxy_plan(
    raw: &Map<String, Value>,
    runtime: &mut ProxyRuntime,
    source: &str,
    target_url: &str,
    refused: &BTreeSet<String>,
    now_ms: i64,
) -> ProxyPlan {
    let pools = list_pools(raw);
    // Go parity: an explicit pool bound on the CONNECTION wins. For a
    // NoAuth provider card (`rotateStrategy` = round-robin/random), the
    // rotation runs over ALL active pools that have URLs (pass 1 skips
    // pools whose URLs are all cooling/refused this turn, pass 2 ignores
    // cooling), rotating to the next pool as refused URLs accumulate.
    let entry = lane_connection_entry(raw, source);
    let entry_bound = entry.map_or_default(bound_pool_id_from_entry);
    if entry_bound.is_empty()
        && let Some(rotation) = provider_pool_rotation(raw, source)
    {
        return resolve_rotating_pool_plan(
            &pools, runtime, source, target_url, rotation, refused, now_ms,
        );
    }

    let pool_id = if entry_bound.is_empty() {
        provider_strategy_pool(raw, source)
    } else {
        entry_bound
    };

    if !pool_id.is_empty() {
        let pools = list_pools(raw);
        let Some(pool) = find_pool(&pools, &pool_id) else {
            return ProxyPlan::Fail(format!("proxy pool {pool_id} not found"));
        };
        if !pool_active(pool) {
            return ProxyPlan::Fail(format!("proxy pool {pool_id} is inactive"));
        }
        let urls = pool_urls(pool);
        if urls.is_empty() {
            return ProxyPlan::Fail(format!("proxy pool {pool_id} has no proxy URL"));
        }
        let no_proxy = pool_no_proxy(pool);
        let strict = pool_strict_proxy(pool);
        let Some(chosen) = pick_pool_url(runtime, &pool_id, &urls, source, refused, now_ms) else {
            return if strict {
                ProxyPlan::Fail(format!(
                    "proxy required but failed (strictProxy=true): no available proxy in pool {pool_id}"
                ))
            } else {
                // Assigned pool proxies never silently fall back to
                // direct — report all URLs refused/cooling for retry.
                ProxyPlan::Fail(format!(
                    "all proxies in pool {pool_id} are cooling down or refused"
                ))
            };
        };
        if should_bypass_no_proxy(target_url, &no_proxy) {
            return ProxyPlan::Ambient { strict: false };
        }
        if parse_proxy_url_field(&chosen, "", "proxyUrl").is_err() {
            return ProxyPlan::Fail(format!("invalid proxy URL in pool {pool_id}"));
        }
        return ProxyPlan::Assigned {
            url: chosen,
            pool_id: Some(pool_id.clone()),
            no_proxy,
            strict,
        };
    }

    // Legacy per-connection proxy.
    let (conn_enabled, conn_url, conn_no_proxy, conn_strict): (bool, String, String, bool) =
        match entry {
            Some(e) => {
                let psd = e.get("providerSpecificData").and_then(Value::as_object);
                let enabled = e
                    .get("connectionProxyEnabled")
                    .and_then(parse_media_bool)
                    .or_else(|| {
                        psd.and_then(|m| m.get("connectionProxyEnabled"))
                            .and_then(parse_media_bool)
                    })
                    .unwrap_or(false);
                let url = e
                    .get("connectionProxyUrl")
                    .or_else(|| psd.and_then(|m| m.get("connectionProxyUrl")))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let no_proxy = e
                    .get("connectionNoProxy")
                    .or_else(|| psd.and_then(|m| m.get("connectionNoProxy")))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let strict = e
                    .get("strictProxy")
                    .and_then(parse_media_bool)
                    .or_else(|| {
                        psd.and_then(|m| m.get("strictProxy"))
                            .and_then(parse_media_bool)
                    })
                    .unwrap_or(false);
                (enabled, url, no_proxy, strict)
            }
            None => (false, String::new(), String::new(), false),
        };
    let proxy_intended = conn_enabled || !conn_url.is_empty();
    if conn_enabled && !conn_url.is_empty() {
        if should_bypass_no_proxy(target_url, &conn_no_proxy) {
            return ProxyPlan::Ambient { strict: false };
        }
        if parse_proxy_url_field(&conn_url, "", "connectionProxyUrl").is_ok() {
            return ProxyPlan::Assigned {
                url: conn_url,
                pool_id: None,
                no_proxy: conn_no_proxy,
                strict: conn_strict,
            };
        }
        return ProxyPlan::Fail("invalid connectionProxyUrl".to_string());
    }
    if conn_strict && proxy_intended {
        return ProxyPlan::Fail("proxy required but failed (strictProxy=true)".to_string());
    }
    ProxyPlan::Ambient { strict: false }
}

/// Build a `wreq::Client` configured for a specific egress plan.
/// For `Assigned`, only proxies matching `noProxy` exclusions fall
/// back to direct (they bypass at the proxy matcher level when
/// `noProxy` is non-empty); TLS fingerprint options are preserved
/// when `bun_fingerprint` is true.
pub fn client_for_plan(
    plan: &ProxyPlan,
    bun_fingerprint: bool,
    connect_timeout: std::time::Duration,
) -> Result<wreq::Client, String> {
    let mut builder = if bun_fingerprint {
        wreq::Client::builder()
            .tls_options(router_providers::fingerprint::bun_tls_options())
            .http1_only()
    } else {
        wreq::Client::builder()
    };
    builder = builder.connect_timeout(connect_timeout);
    match plan {
        ProxyPlan::Ambient { .. } | ProxyPlan::Fail(_) => {
            // Default builder keeps `auto_sys_proxy = true`; callers must never
            // dial on ProxyPlan::Fail (guarded in send_once_with_plan).
        }
        ProxyPlan::Assigned { url, no_proxy, .. } => {
            let mut proxy = wreq::Proxy::all(url.as_str()).map_err(|e| e.to_string())?;
            if !no_proxy.trim().is_empty() {
                // Only pass patterns wreq's NoProxy parser accepts;
                // primary bypass is already handled in resolver.
                let cleaned = sanitize_no_proxy_list(no_proxy);
                if !cleaned.is_empty() {
                    proxy = proxy.no_proxy(wreq::NoProxy::from_string(&cleaned));
                }
            }
            builder = builder.proxy(proxy);
        }
    }
    builder.build().map_err(|e| e.to_string())
}

fn sanitize_no_proxy_list(no_proxy: &str) -> String {
    no_proxy
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains("://"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Classify an upstream status/body as an OpenCode free-tier
/// refusal that justifies rotating the proxy pool (Go
/// `isOpencodeFreeTierRefusal`).
#[must_use]
pub fn is_free_tier_refusal(source: &str, status: u16, body: &[u8]) -> bool {
    if !matches!(source, "zen" | "opencode" | "opencode-zen" | "opencode-go") {
        return false;
    }
    let text = String::from_utf8_lossy(body);
    (status == 403 && text.contains("FreeTierError"))
        || (status == 429 && text.contains("FreeUsageLimitError"))
}

/// Whether an HTTP send error is a proxy transport failure
/// (used for cooldown + rotation instead of direct fallback).
#[must_use]
pub fn is_proxy_transport_error(err: &wreq::Error) -> bool {
    if err.is_proxy_connect() {
        return true;
    }
    let text = err.to_string().to_ascii_lowercase();
    [
        "proxy",
        "socks5",
        "socks ",
        "connect tunnel failed",
        "proxyconnect",
        "proxy authentication required",
    ]
    .iter()
    .any(|needle| text.contains(needle))
        || err.is_timeout()
}

/// Whether an assigned proxy response status/body signals a
/// proxy-level refusal (`403` with `x-proxy-error` header).
#[must_use]
pub fn is_proxy_refusal_response(status: u16, has_proxy_error_header: bool) -> bool {
    status == 403 && has_proxy_error_header
}

/// Parse `Retry-After` header value (seconds or HTTP date — only
/// numeric seconds used, matching bounded behavior).
#[must_use]
pub fn retry_after_ms(headers: &BTreeMap<String, String>) -> Option<i64> {
    headers
        .get("retry-after")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|secs| *secs >= 0)
        .map(|secs| (secs * 1000).min(MAX_PROXY_COOLDOWN_MS))
}

pub const DEFAULT_COOLDOWN_MS: i64 = DEFAULT_PROXY_COOLDOWN_MS;

/// Adapter used by `lib.rs` to send through an egress plan while
/// keeping `send_once`'s signature thin. Builds (or reuses cached)
/// a `wreq::Client` per `(egress URL, strict, fingerprint)` key.
#[derive(Default)]
pub struct ClientCache {
    entries: Mutex<BTreeMap<String, wreq::Client>>,
}

impl ClientCache {
    pub fn get_or_build(
        &self,
        plan: &ProxyPlan,
        bun_fingerprint: bool,
        connect_timeout: std::time::Duration,
    ) -> Result<wreq::Client, String> {
        let key = match plan {
            ProxyPlan::Ambient { .. } | ProxyPlan::Fail(_) => "ambient".to_string(),
            ProxyPlan::Assigned { url, no_proxy, .. } => {
                format!("proxy\x00{bun_fingerprint}\x00{no_proxy}\x00{url}")
            }
        };
        if let Ok(guard) = self.entries.lock()
            && let Some(client) = guard.get(&key)
        {
            return Ok(client.clone());
        }
        let client = client_for_plan(plan, bun_fingerprint, connect_timeout)?;
        if let Ok(mut guard) = self.entries.lock() {
            if guard.len() >= 128
                && let Some(oldest) = guard.keys().next().cloned()
            {
                guard.remove(&oldest);
            }
            guard.insert(key, client.clone());
        }
        Ok(client)
    }
}

/// Probe a proxy URL using Go's dual-URL rule: `GET` primary
/// (`<400` passes), on transport failure or `>=400` retry secondary
/// (`<400` passes). Returns `(success, latency_ms, error_text)`.
pub async fn probe_dialable_proxy(proxy_url: &str) -> (bool, i64, String) {
    if parse_proxy_url_field(proxy_url, "", "proxyUrl").is_err() {
        return (false, 0, "invalid proxy URL".to_string());
    }
    let plan = ProxyPlan::Assigned {
        url: proxy_url.to_string(),
        pool_id: None,
        no_proxy: String::new(),
        strict: true,
    };
    let client = match wreq::Client::builder()
        .proxy(match wreq::Proxy::all(proxy_url) {
            Ok(p) => p,
            Err(e) => return (false, 0, e.to_string()),
        })
        .connect_timeout(std::time::Duration::from_secs(5))
        .pool_idle_timeout(std::time::Duration::from_millis(1))
        .build()
    {
        Ok(c) => c,
        Err(e) => return (false, 0, e.to_string()),
    };
    let _ = plan;
    let mut last_err = String::new();
    for target in [PRIMARY_PROBE_URL, SECONDARY_PROBE_URL] {
        let started = Instant::now();
        match client
            .get(target)
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await
        {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if status < 400 {
                    let ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
                    return (true, ms, String::new());
                }
                last_err = format!("HTTP {status} from probe target");
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    (false, 0, last_err)
}

/// Probe a pool by id: loads active/inactive pool (test allowed on
/// inactive pools too), picks `NextURL()` rotation, probes and
/// returns `(body, next_raw_option)` for the HTTP handler to persist.
pub async fn test_pool_by_id(
    raw: &Map<String, Value>,
    runtime: &mut ProxyRuntime,
    id: &str,
    now_ms: i64,
) -> (Value, Option<Map<String, Value>>) {
    let pools = list_pools(raw);
    let Some(pool) = find_pool(&pools, id) else {
        return (
            json!({ "success": false, "status": "failed", "latency": 0, "error": "proxy pool not found" }),
            None,
        );
    };
    let urls = pool_urls(pool);
    let Some(url) = pick_pool_url(runtime, id, &urls, "probe", &BTreeSet::new(), now_ms) else {
        let next = proxy_pool_apply_health(raw, id, false, 0, "pool has no proxy URL", now_ms);
        return (
            json!({ "success": false, "status": "failed", "latency": 0, "error": "pool has no proxy URL" }),
            next,
        );
    };
    if is_edge_relay_pool(pool) {
        // Edge relay probe: GET the relay URL with x-relay-target/path.
        let client = match client_for_plan(
            &ProxyPlan::Ambient { strict: false },
            false,
            std::time::Duration::from_secs(10),
        ) {
            Ok(c) => c,
            Err(e) => {
                return (
                    json!({ "success": false, "status": "failed", "latency": 0, "error": e }),
                    None,
                );
            }
        };
        let started = Instant::now();
        let result = client
            .get(&url)
            .header("x-relay-target", "https://httpbin.org")
            .header("x-relay-path", "/get")
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await;
        return match result {
            Ok(resp) if resp.status().as_u16() < 400 => {
                let ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                let next = proxy_pool_apply_health(raw, id, true, ms, "", now_ms);
                (
                    json!({ "success": true, "status": "passed", "latency": ms }),
                    next,
                )
            }
            Ok(resp) => {
                let msg = format!("relay returned HTTP {}", resp.status().as_u16());
                let next = proxy_pool_apply_health(raw, id, false, 0, &msg, now_ms);
                (
                    json!({ "success": false, "status": "failed", "latency": 0, "error": msg }),
                    next,
                )
            }
            Err(e) => {
                let msg = e.to_string();
                let next = proxy_pool_apply_health(raw, id, false, 0, &msg, now_ms);
                (
                    json!({ "success": false, "status": "failed", "latency": 0, "error": msg }),
                    next,
                )
            }
        };
    }
    let (ok, latency_ms, err_text) = probe_dialable_proxy(&url).await;
    let next = proxy_pool_apply_health(raw, id, ok, latency_ms, &err_text, now_ms);
    let body = if ok {
        json!({ "success": true, "status": "passed", "latency": latency_ms })
    } else {
        json!({ "success": false, "status": "failed", "latency": 0, "error": err_text })
    };
    (body, next)
}

/// `POST /api/settings/proxy-test` pure validation + result mapping.
pub fn proxy_test_request(body: &str) -> Result<(String, String, u64), WriteOutcome> {
    let payload: Map<String, Value> = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let proxy_url = payload
        .get("proxyUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if proxy_url.is_empty() {
        return Err(validation_error("proxyUrl", "is required"));
    }
    if parse_proxy_url_field(&proxy_url, "", "proxyUrl").is_err() {
        return Err(validation_error("proxyUrl", "must be a valid proxy URL"));
    }
    let test_url = payload
        .get("testUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_PROXY_TEST_URL)
        .to_string();
    let Some(parts) = parse_url_parts(&test_url) else {
        return Err(validation_error(
            "testUrl",
            "must be a valid http/https URL",
        ));
    };
    if parts.scheme != "http" && parts.scheme != "https" {
        return Err(validation_error(
            "testUrl",
            "must be a valid http/https URL",
        ));
    }
    let timeout_ms = payload
        .get("timeoutMs")
        .and_then(Value::as_u64)
        .unwrap_or(8000)
        .clamp(100, 30_000);
    Ok((proxy_url, test_url, timeout_ms))
}

pub async fn run_proxy_test(proxy_url: &str, test_url: &str, timeout_ms: u64) -> (u16, Value) {
    let proxy = match wreq::Proxy::all(proxy_url) {
        Ok(p) => p,
        Err(e) => return (400, json!({ "ok": false, "error": e.to_string() })),
    };
    let client = match wreq::Client::builder()
        .proxy(proxy)
        .connect_timeout(std::time::Duration::from_millis(timeout_ms))
        .build()
    {
        Ok(c) => c,
        Err(e) => return (500, json!({ "ok": false, "error": e.to_string() })),
    };
    let started = Instant::now();
    match client
        .head(test_url)
        .header("user-agent", "9Router")
        .timeout(std::time::Duration::from_millis(timeout_ms))
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let status_text = resp.status().canonical_reason().unwrap_or("");
            let elapsed_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
            if (200..300).contains(&status) {
                (
                    200,
                    json!({ "ok": true, "status": status, "statusText": status_text, "url": test_url, "elapsedMs": elapsed_ms }),
                )
            } else {
                (status, json!({ "ok": false, "error": "Proxy test failed" }))
            }
        }
        Err(e) => (500, json!({ "ok": false, "error": e.to_string() })),
    }
}

/// Helper for tests/diagnostics: `Uri` round-trip check.
#[must_use]
pub fn is_valid_uri(raw: &str) -> bool {
    raw.parse::<Uri>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_proxy_matching_matches_go_suffix_rules() {
        assert!(should_bypass_no_proxy(
            "https://api.openai.com/v1",
            "openai.com"
        ));
        assert!(should_bypass_no_proxy(
            "https://sub.openai.com/v1",
            ".OpenAI.COM"
        ));
        assert!(should_bypass_no_proxy("https://anything.example/x", "*"));
        assert!(!should_bypass_no_proxy(
            "https://notopenai.com/v1",
            "openai.com"
        ));
        assert!(!should_bypass_no_proxy(
            "https://api.openai.com:443/v1",
            "other.com, another.net"
        ));
        assert!(should_bypass_no_proxy(
            "https://a.other.com/x",
            "other.com:8443"
        ));
    }

    #[test]
    fn pool_crud_and_bound_delete_protection() {
        let base = Map::new();
        let created = proxy_pool_create(
            &base,
            r#"{"proxyUrl":"http://127.0.0.1:8080","name":"Local"}"#,
            1_700_000_000_000,
        );
        assert_eq!(created.status, 200, "{}", created.body);
        let raw = created.raw.unwrap();
        let pool_id = raw["proxyPools"][0]["id"].as_str().unwrap().to_string();
        assert_eq!(raw["proxyPools"][0]["type"], json!("http"));
        assert_eq!(raw["proxyPools"][0]["testStatus"], json!("unknown"));

        // socks5 auto-detection and scheme mismatch validation
        let socks = proxy_pool_create(
            &raw,
            r#"{"proxyUrl":"socks5://127.0.0.1:1080"}"#,
            1_700_000_001_000,
        );
        assert_eq!(socks.raw.unwrap()["proxyPools"][1]["type"], json!("socks5"));
        let bad = proxy_pool_create(
            &base,
            r#"{"type":"socks5","proxyUrl":"http://127.0.0.1:8080"}"#,
            0,
        );
        assert_eq!(bad.status, 400);
        let multi = proxy_pool_create(&base, r#"{"urls":["http://a:1","http://b:2"]}"#, 0);
        assert_eq!(multi.status, 400);

        // Bind connection via connection_update_with_pools
        let bind_body = format!(r#"{{"proxyPoolId":"{pool_id}"}}"#);
        let bound = connection_update_with_pools(&raw, "opencode", &bind_body);
        assert_eq!(bound.status, 200, "{}", bound.body);
        let bound_raw = bound.raw.unwrap();

        let del = proxy_pool_delete(&bound_raw, &pool_id, 0);
        assert_eq!(del.status, 409);
        assert_eq!(del.body["boundConnectionCount"], json!(1));

        let view = crate::dashboard_api::synthetic_connections_state(&bound_raw, &[], &[]);
        assert_eq!(view[0].id, "opencode");
        let sanitized = crate::dashboard_api::sanitize_connection(&view[0], 0);
        assert_eq!(
            sanitized["providerSpecificData"]["proxyPoolId"],
            json!(pool_id)
        );

        // Unbind via "__none__"
        let unbound =
            connection_update_with_pools(&bound_raw, "opencode", r#"{"proxyPoolId":"__none__"}"#);
        let unbound_raw = unbound.raw.unwrap();
        let del2 = proxy_pool_delete(&unbound_raw, &pool_id, 0);
        assert_eq!(del2.status, 200, "{}", del2.body);
    }

    #[test]
    fn resolution_precedence_strictness_and_no_proxy_bypass() {
        let created = proxy_pool_create(
            &Map::new(),
            r#"{"proxyUrl":"http://proxy.local:3128","strictProxy":true,"noProxy":"internal.lan"}"#,
            1000,
        );
        let raw = created.raw.unwrap();
        let pid = raw["proxyPools"][0]["id"].as_str().unwrap().to_string();
        let raw = connection_update_with_pools(
            &raw,
            "kilocode",
            &format!(r#"{{"proxyPoolId":"{pid}"}}"#),
        )
        .raw
        .unwrap();
        let mut rt = ProxyRuntime::default();

        // Bound lane resolves to pool proxy even with strict=true
        match resolve_proxy_plan(
            &raw,
            &mut rt,
            "kilo",
            "https://ai-gateway.kilo.ai/chat",
            &BTreeSet::new(),
            1000,
        ) {
            ProxyPlan::Assigned {
                url,
                pool_id,
                strict,
                ..
            } => {
                assert_eq!(url, "http://proxy.local:3128");
                assert_eq!(pool_id.as_deref(), Some(pid.as_str()));
                assert!(strict);
            }
            other => panic!("expected Assigned, got {other:?}"),
        }
        // Unbound lane does NOT inherit the other lane's pool
        assert!(matches!(
            resolve_proxy_plan(
                &raw,
                &mut rt,
                "zen",
                "https://opencode.ai/zen/v1/chat/completions",
                &BTreeSet::new(),
                1000
            ),
            ProxyPlan::Ambient { strict: false }
        ));
        // noProxy match bypasses to ambient direct (not strict)
        assert!(matches!(
            resolve_proxy_plan(
                &raw,
                &mut rt,
                "kilo",
                "https://internal.lan/v1",
                &BTreeSet::new(),
                1000
            ),
            ProxyPlan::Ambient { strict: false }
        ));
        // Inactive pool fails closed rather than going direct
        let mut inactive = raw.clone();
        inactive["proxyPools"][0]["isActive"] = json!(false);
        assert!(matches!(
            resolve_proxy_plan(
                &inactive,
                &mut rt,
                "kilo",
                "https://ai-gateway.kilo.ai/chat",
                &BTreeSet::new(),
                1000
            ),
            ProxyPlan::Fail(_)
        ));
    }

    #[test]
    fn legacy_connection_proxy_and_strict_proxy_fail_closed() {
        let mut raw = Map::new();
        raw.insert(
            "connectionState".to_string(),
            json!({
                "kilocode": {
                    "connectionProxyEnabled": true,
                    "connectionProxyUrl": "socks5://127.0.0.1:1080",
                    "connectionNoProxy": "localhost"
                }
            }),
        );
        let mut rt = ProxyRuntime::default();
        assert!(matches!(
            resolve_proxy_plan(
                &raw,
                &mut rt,
                "kilo",
                "https://api.example.com/v1",
                &BTreeSet::new(),
                0
            ),
            ProxyPlan::Assigned { .. }
        ));
        assert!(matches!(
            resolve_proxy_plan(
                &raw,
                &mut rt,
                "kilo",
                "http://localhost:8080/health",
                &BTreeSet::new(),
                0
            ),
            ProxyPlan::Ambient { strict: false }
        ));
    }

    #[test]
    fn failed_health_disables_pool() {
        let created = proxy_pool_create(&Map::new(), r#"{"proxyUrl":"http://127.0.0.1:1"}"#, 1000);
        let raw = created.raw.unwrap();
        let id = raw["proxyPools"][0]["id"].as_str().unwrap();
        let failed =
            proxy_pool_apply_health(&raw, id, false, 0, "connection refused", 2000).unwrap();
        assert_eq!(failed["proxyPools"][0]["isActive"], json!(false));
        assert_eq!(failed["proxyPools"][0]["testStatus"], json!("failed"));
        assert_eq!(
            failed["proxyPools"][0]["lastError"],
            json!("connection refused")
        );
    }

    #[test]
    fn provider_strategy_round_robin_rotates_across_all_active_pools() {
        let mut raw = Map::new();
        raw.insert(
            "proxyPools".to_string(),
            json!([
                {"id": "pa", "proxyUrl": "http://p1:8001", "type": "http", "isActive": true},
                {"id": "pb", "proxyUrl": "http://p2:8002", "type": "http", "isActive": true},
                {"id": "pc", "proxyUrl": "http://p3:8003", "type": "http", "isActive": false}
            ]),
        );
        raw.insert(
            "providerStrategies".to_string(),
            json!({
                "opencode": {"proxyPoolId": "pa", "rotateStrategy": "round-robin"},
                "kilocode": {"rotateStrategy": "round-robin"}
            }),
        );
        let mut rt = ProxyRuntime::default();
        let mut seen = BTreeSet::new();
        for _ in 0..4 {
            if let ProxyPlan::Assigned { url, pool_id, .. } = resolve_proxy_plan(
                &raw,
                &mut rt,
                "zen",
                "https://opencode.ai/zen/v1/chat/completions",
                &BTreeSet::new(),
                0,
            ) {
                assert_ne!(
                    pool_id.as_deref(),
                    Some("pc"),
                    "inactive pool must be skipped"
                );
                seen.insert(url);
            } else {
                panic!("expected Assigned");
            }
        }
        assert_eq!(
            seen.len(),
            2,
            "rotation should alternate between the 2 active pools, saw {seen:?}"
        );
        // kilocode uses its own independent cursor and also rotates across all active pools
        assert!(matches!(
            resolve_proxy_plan(
                &raw,
                &mut rt,
                "kilo",
                "https://ai-gateway.kilo.ai/chat",
                &BTreeSet::new(),
                0
            ),
            ProxyPlan::Assigned { .. }
        ));
        // Explicit connection-level binding overrides provider rotation
        let raw = connection_update_with_pools(&raw, "opencode", r#"{"proxyPoolId":"pb"}"#)
            .raw
            .unwrap();
        for _ in 0..3 {
            if let ProxyPlan::Assigned { pool_id, .. } = resolve_proxy_plan(
                &raw,
                &mut rt,
                "zen",
                "https://opencode.ai/zen/v1/chat/completions",
                &BTreeSet::new(),
                0,
            ) {
                assert_eq!(pool_id.as_deref(), Some("pb"));
            } else {
                panic!("expected Assigned");
            }
        }
    }

    #[tokio::test]
    async fn client_for_plan_routes_through_proxy_and_never_replays_direct() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // Mock HTTP proxy: answers any request with a marker body and
        // records that it received an absolute-form URI.
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = proxy_listener.accept().await {
                let tx = tx.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let _ = tx.send(req).await;
                    let body = b"PROXIED";
                    let head = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(body).await;
                });
            }
        });

        let plan = ProxyPlan::Assigned {
            url: format!("http://{proxy_addr}"),
            pool_id: Some("p1".into()),
            no_proxy: String::new(),
            strict: true,
        };
        let client = client_for_plan(&plan, false, std::time::Duration::from_secs(2)).unwrap();
        let resp = client
            .get("http://nonexistent-target.invalid/probe-path")
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await
            .expect("sent via proxy")
            .bytes()
            .await
            .unwrap();
        assert_eq!(&resp[..], b"PROXIED");
        let seen = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            seen.starts_with("GET http://nonexistent-target.invalid/probe-path "),
            "request line: {seen}"
        );

        // Unreachable assigned proxy must fail closed, never fall back to direct.
        let dead_plan = ProxyPlan::Assigned {
            url: "http://127.0.0.1:9".to_string(), // discard port closed
            pool_id: None,
            no_proxy: String::new(),
            strict: true,
        };
        let dead_client =
            client_for_plan(&dead_plan, false, std::time::Duration::from_millis(800)).unwrap();
        let result = dead_client
            .get("http://nonexistent-target.invalid/")
            .timeout(std::time::Duration::from_secs(2))
            .send()
            .await;
        assert!(
            result.is_err(),
            "assigned proxy failure must not succeed direct"
        );
    }

    #[test]
    fn free_tier_refusal_classification() {
        assert!(is_free_tier_refusal(
            "zen",
            429,
            br#"{"error":"FreeUsageLimitError"}"#
        ));
        assert!(is_free_tier_refusal(
            "zen",
            403,
            br#"{"error":"FreeTierError"}"#
        ));
        assert!(!is_free_tier_refusal(
            "kilo",
            429,
            br#"{"error":"FreeUsageLimitError"}"#
        ));
        assert!(!is_free_tier_refusal(
            "zen",
            429,
            br#"{"error":"rate limit"}"#
        ));
    }
}
