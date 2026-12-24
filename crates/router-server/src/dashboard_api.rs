//! Dashboard core `/api` read views: pure `serde_json::Value`
//! builders behind the handlers in `lib.rs`.
//!
//! Shapes port 9router-go's dashboard handlers (`settings.go`,
//! `connections.go`, `connections_sanitize.go`,
//! `provider_catalog.go`, `suggestedmodels.go`) onto this
//! router's two keyless lanes. There is no connection/key/node
//! store here: connections are synthetic rows for the Zen and
//! Kilo free lanes, built through the same sanitizer port so
//! the wire shape (allowlisted `data` fields, masked secret
//! hint, effective status) matches a stored row's. No key
//! material is ever placed in a synthetic row's `data`, so
//! `apiKeyMasked` is absent rather than masked.

use router_core::config_store::{Combo, PluginsConfig};
use serde_json::{Map, Value, json};

/// Fetcher pair for the OpenCode free lane (registry entry).
pub const OPENCODE_FETCHER_URL: &str = "https://opencode.ai/zen/v1/models";
/// Fetcher pair for the Kilo free lane (registry entry).
pub const KILO_FETCHER_URL: &str = "https://ai-gateway.kilo.ai/api/v1/models";

// ---------- settings ----------

/// Keys never served or exported (1b-0 unified denylist):
/// 9router-go's `secretSettingKeys` plus the server-managed
/// `ssoLastTestOk`/`tokenVersion`, tunnel/tailscale secrets,
/// and this router's own secrets (`kiloApiKey`, and
/// `localUpstreams` whose entries carry per-upstream keys —
/// plaintext or vault-sealed, neither ever leaves).
pub const SECRET_KEYS: [&str; 24] = [
    "password",
    "newPassword",
    "currentPassword",
    "oidcClientSecret",
    "webhookSecret",
    "ssoLastTestOk",
    "mitmSudoEncrypted",
    "kiloApiKey",
    "localUpstreams",
    "kiloApiKeyWrappedDek",
    "kiloApiKeyCiphertext",
    "tunnelToken",
    "tunnelCfApiToken",
    "cfApiToken",
    "tailscaleAuthKey",
    "tokenVersion",
    // Secret-shaped top-level plants (audit 2026-12-24):
    // credential sections and token fields that must never
    // round-trip through settings/export/import.
    "apiKey",
    "apiKeys",
    "authToken",
    "accessToken",
    "refreshToken",
    "providerConnections",
    "providerNodes",
    "proxyPools",
];

/// Recursively drop secret-shaped fields from a settings
/// value (nested plants like `{"foo":{"apiKey":...}}` or a
/// pre-existing `x-api-key` override header). Needles are
/// precise so legitimate counters (`maxTokens`) survive.
#[must_use]
pub fn sanitize_secret_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| {
                    let lower = key.to_ascii_lowercase();
                    !SECRET_KEYS.contains(&key.as_str())
                        && ![
                            "apikey",
                            "api_key",
                            "x-api-key",
                            "secret",
                            "password",
                            "authorization",
                            "cookie",
                            "credential",
                            "wrappeddek",
                            "ciphertext",
                            "privatekey",
                            "accesstoken",
                            "refreshtoken",
                            "authtoken",
                        ]
                        .iter()
                        .any(|needle| lower.contains(needle))
                })
                .map(|(key, value)| (key.clone(), sanitize_secret_value(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(sanitize_secret_value).collect()),
        other => other.clone(),
    }
}

/// `GET /api/settings`: the raw config map minus secrets, with
/// `navVisibility` / `displayCurrency` / whitelabel fields
/// normalized when present (the Go sub-sanitizers), then the
/// owned overlay: token-saver plugin toggles/levels from the
/// stored plugins, and the real auth state (1a-iii:
/// `requireApiKey` = a client key is stored, `requireLogin`
/// / `hasPassword` from the auth store — never raw config,
/// whose legacy auth keys are stripped here too). Unknown
/// raw fields round-trip untouched.
pub fn settings_view(
    raw: &Map<String, Value>,
    plugins: &PluginsConfig,
    auth: &crate::auth::AuthSnapshot,
    require_api_key: bool,
) -> Value {
    let mut out: Map<String, Value> = raw
        .iter()
        .filter(|(key, _)| !SECRET_KEYS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), sanitize_secret_value(value)))
        .collect();
    sanitize_nav_visibility(&mut out);
    sanitize_display_currency(&mut out);
    sanitize_whitelabel(&mut out);
    out.insert("rtkEnabled".to_string(), json!(plugins.rtk.enabled));
    out.insert(
        "rtkIntensity".to_string(),
        json!(match plugins.rtk.level.as_str() {
            "lite" => "minimal",
            "ultra" => "aggressive",
            _ => "standard",
        }),
    );
    out.insert("cavemanEnabled".to_string(), json!(plugins.caveman.enabled));
    out.insert(
        "cavemanLevel".to_string(),
        json!(plugins.caveman.level.clone()),
    );
    out.insert(
        "ponytailEnabled".to_string(),
        json!(plugins.ponytail.enabled),
    );
    out.insert(
        "ponytailLevel".to_string(),
        json!(plugins.ponytail.level.clone()),
    );
    out.insert("adhdEnabled".to_string(), json!(plugins.adhd.enabled));
    out.insert("adhdLevel".to_string(), json!(plugins.adhd.level.clone()));
    // Guardrails inbound tap: typed, default false (opt-in;
    // Go defaults on, the vendored UI defaults true when the
    // field is absent — the typed overlay is what makes the
    // panel show the real state).
    out.insert(
        "guardrailsEnabled".to_string(),
        json!(crate::guardrails::guardrails_enabled(raw)),
    );
    out.remove("tokenVersion");
    out.insert("requireApiKey".to_string(), json!(require_api_key));
    out.insert("requireLogin".to_string(), json!(auth.require_login()));
    out.insert("hasPassword".to_string(), json!(auth.has_password));
    Value::Object(out)
}

/// `sanitizeNavVisibility`: re-read through the normalizer; a
/// value that normalizes to nothing is dropped.
fn sanitize_nav_visibility(settings: &mut Map<String, Value>) {
    let Some(raw) = settings.get("navVisibility") else {
        return;
    };
    match normalize_nav_visibility(raw) {
        Some(normalized) => {
            settings.insert("navVisibility".to_string(), normalized);
        }
        None => {
            settings.remove("navVisibility");
        }
    }
}

/// `normalizeNavVisibility`: `{hidden: [...], order?: [...]}`
/// with ids lower-cased, pattern-filtered, de-duplicated and
/// capped; `settings` can be reordered but never hidden.
/// `None` when the payload carries no usable list.
fn normalize_nav_visibility(value: &Value) -> Option<Value> {
    let container = value.as_object()?;
    let hidden = nav_ids_in_shape(nav_ids_from_list(container.get("hidden")?)?, true, 32);
    let mut normalized = Map::new();
    normalized.insert("hidden".to_string(), json!(hidden));
    if let Some(raw_order) = container.get("order") {
        let order = nav_ids_in_shape(nav_ids_from_list(raw_order)?, false, 64);
        normalized.insert("order".to_string(), json!(order));
    }
    Some(Value::Object(normalized))
}

fn nav_ids_from_list(value: &Value) -> Option<Vec<String>> {
    let items = value.as_array()?;
    Some(
        items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
    )
}

fn nav_ids_in_shape(candidates: Vec<String>, exclude_settings: bool, limit: usize) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for candidate in candidates {
        let id = candidate.trim().to_lowercase();
        let valid = (1..=32).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !valid || (exclude_settings && id == "settings") || ids.contains(&id) {
            continue;
        }
        if ids.len() == limit {
            break;
        }
        ids.push(id);
    }
    ids
}

/// `sanitizeDisplayCurrency`: same drop-if-unusable rule.
fn sanitize_display_currency(settings: &mut Map<String, Value>) {
    let Some(raw) = settings.get("displayCurrency") else {
        return;
    };
    match normalize_display_currency(raw) {
        Some(normalized) => {
            settings.insert("displayCurrency".to_string(), normalized);
        }
        None => {
            settings.remove("displayCurrency");
        }
    }
}

/// `normalizeDisplayCurrency`: `{code, rates, showBoth,
/// updatedAt?}`; `None` with no usable code and no usable
/// rate. A rates-only payload defaults the code to USD.
fn normalize_display_currency(value: &Value) -> Option<Value> {
    let container = value.as_object()?;
    let code = container.get("code").and_then(normalize_currency_code);
    let rates = normalize_currency_rates(container.get("rates"));
    if code.is_none() && rates.is_empty() {
        return None;
    }
    let show_both = container
        .get("showBoth")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut out = Map::new();
    out.insert(
        "code".to_string(),
        json!(code.unwrap_or_else(|| "USD".to_string())),
    );
    out.insert("rates".to_string(), Value::Object(rates));
    out.insert("showBoth".to_string(), json!(show_both));
    if let Some(stamp) = container
        .get("updatedAt")
        .and_then(Value::as_str)
        .filter(|text| parse_rfc3339_ms(text).is_some())
    {
        out.insert("updatedAt".to_string(), json!(stamp));
    }
    Some(Value::Object(out))
}

fn normalize_currency_code(raw: &Value) -> Option<String> {
    let code = raw.as_str()?.trim().to_uppercase();
    (code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase())).then_some(code)
}

/// Rates keep only usable codes/values, first spelling of a
/// code wins, capped at 24 after sorting so survival does not
/// depend on map order.
fn normalize_currency_rates(value: Option<&Value>) -> Map<String, Value> {
    let mut valid: Vec<(String, f64)> = Vec::new();
    if let Some(raw) = value.and_then(Value::as_object) {
        for (key, candidate) in raw {
            let Some(code) = normalize_currency_code(&Value::String(key.clone())) else {
                continue;
            };
            let Some(rate) = candidate
                .as_f64()
                .filter(|rate| rate.is_finite() && *rate > 0.0 && *rate <= 1e9)
            else {
                continue;
            };
            if valid.iter().any(|(seen, _)| *seen == code) {
                continue;
            }
            valid.push((code, rate));
        }
    }
    valid.sort_by(|a, b| a.0.cmp(&b.0));
    valid.truncate(24);
    valid
        .into_iter()
        .map(|(code, rate)| {
            // Go re-marshals the float64, so 16400.0 serves as
            // 16400; match that instead of serde's 16400.0.
            #[allow(clippy::cast_possible_truncation)] // integral rate <= 1e9
            let value = if rate.fract() == 0.0 {
                json!(rate as i64)
            } else {
                json!(rate)
            };
            (code, value)
        })
        .collect()
}

/// `sanitizeWhitelabel`: each branding field re-read through
/// its normalizer; invalid or empty values are dropped.
fn sanitize_whitelabel(settings: &mut Map<String, Value>) {
    for (key, max_runes) in [
        ("appName", 60),
        ("appDescription", 200),
        ("appTagline", 80),
        ("trayAppName", 60),
    ] {
        if let Some(value) = settings.get(key) {
            match normalize_capped_text(value, max_runes) {
                Some(text) if !text.is_empty() => {
                    settings.insert(key.to_string(), json!(text));
                }
                _ => {
                    settings.remove(key);
                }
            }
        }
    }
    for key in ["appLogoUrl", "loginLogo", "trayIcon"] {
        if let Some(value) = settings.get(key) {
            match normalize_logo_url(value) {
                Some(url) if !url.is_empty() => {
                    settings.insert(key.to_string(), json!(url));
                }
                _ => {
                    settings.remove(key);
                }
            }
        }
    }
}

fn normalize_capped_text(value: &Value, max_runes: usize) -> Option<String> {
    let text = value.as_str()?.trim();
    Some(text.chars().take(max_runes).collect())
}

/// Logo URLs: an `https:` URL or a local absolute path; a
/// protocol-relative `//host` is refused. Capped at 500
/// bytes (Go `len`), over-cap clears rather than truncates.
fn normalize_logo_url(value: &Value) -> Option<String> {
    let logo = value.as_str()?.trim();
    if logo.len() > 500 {
        return None;
    }
    if logo.is_empty() {
        return Some(String::new());
    }
    let is_local = logo.starts_with('/') && !logo.starts_with("//");
    let is_https = logo
        .split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"));
    (is_https || is_local).then(|| logo.to_string())
}

// ---------- connections ----------

/// One connection row before sanitizing (`models.
/// ProviderConnection`): `data` is the parsed data blob
/// (`Null`/non-object when absent or unparsable, which the Go
/// sanitizer answers with the bare safe fields).
pub struct ConnectionInput {
    pub id: String,
    pub provider: String,
    pub auth_type: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub priority: Option<i64>,
    pub is_active: i64,
    pub created_at: String,
    pub updated_at: String,
    pub data: Value,
    pub expires_at: Option<String>,
    pub expiry_type: String,
    pub alert_days: Option<i64>,
    pub last_checked: Option<String>,
    pub note: Option<String>,
}

/// `data` fields the dashboard may see; secret keys
/// (`apiKey`/`accessToken`/...) stay dropped.
const CONNECTION_DATA_FIELDS: [&str; 25] = [
    "proxyPoolId",
    "connectionProxyEnabled",
    "connectionProxyUrl",
    "connectionNoProxy",
    "displayName",
    "defaultModel",
    "testStatus",
    "lastError",
    "lastErrorAt",
    "errorCode",
    "expiresAt",
    "lastUsedAt",
    "consecutiveUseCount",
    "globalPriority",
    "plan",
    "message",
    "backoffLevel",
    "rateLimitedUntil",
    "rateLimit",
    "rateLimitsByModel",
    "ignoreRateLimit",
    "freebuffModel",
    "assignedModel",
    "freebucks",
    "allowPrivateNetworking",
];

/// `providerSpecificData` fields the dashboard may see.
const PROVIDER_SPECIFIC_FIELDS: [&str; 30] = [
    "baseUrl",
    "azureEndpoint",
    "deployment",
    "apiVersion",
    "accountId",
    "vertexApiVersion",
    "region",
    "projectId",
    "resourceUrl",
    "proxyPoolId",
    "connectionProxyEnabled",
    "connectionProxyUrl",
    "connectionNoProxy",
    "githubLogin",
    "githubName",
    "githubEmail",
    "githubUserId",
    "username",
    "firstName",
    "lastName",
    "authMethod",
    "authKind",
    "profileArn",
    "accessKeyId",
    "profile",
    "disabledKinds",
    "mediaEnabled",
    "isMediaActive",
    "enabledModels",
    "chatgptPlanType",
];

/// Port of `sanitizeProviderConnection`: only safe fields
/// leave the server, the credential (if any) only as
/// `apiKeyMasked`, plus derived expiry/media/effective
/// status. `now_ms` is injected for the cooldown/expiry
/// derivations Go reads from the wall clock.
pub fn sanitize_connection(conn: &ConnectionInput, now_ms: i64) -> Value {
    let mut safe = Map::new();
    safe.insert("id".to_string(), json!(conn.id));
    safe.insert("provider".to_string(), json!(conn.provider));
    safe.insert("authType".to_string(), json!(conn.auth_type));
    safe.insert("isActive".to_string(), json!(conn.is_active));
    safe.insert("createdAt".to_string(), json!(conn.created_at));
    safe.insert("updatedAt".to_string(), json!(conn.updated_at));
    if let Some(name) = &conn.name {
        safe.insert("name".to_string(), json!(mask_connection_name(name)));
    }
    if let Some(email) = &conn.email {
        safe.insert("email".to_string(), json!(email));
    }
    if let Some(priority) = conn.priority {
        safe.insert("priority".to_string(), json!(priority));
    }
    let Some(data) = conn.data.as_object() else {
        return Value::Object(safe);
    };
    if let Some(secret) = connection_secret_hint(data) {
        safe.insert(
            "apiKeyMasked".to_string(),
            json!(mask_connection_secret(secret)),
        );
    }
    for field in CONNECTION_DATA_FIELDS {
        let Some(value) = data.get(field).filter(|v| !v.is_null()) else {
            continue;
        };
        if field == "lastError" {
            insert_last_error(&mut safe, value);
        } else {
            safe.insert(field.to_string(), value.clone());
        }
    }
    for (key, value) in data {
        if key.starts_with("modelLock_") && !value.is_null() {
            safe.insert(key.clone(), value.clone());
        }
    }
    // Registry expiry wins over the blob's own expiresAt.
    if let Some(expires_at) = conn.expires_at.as_deref().filter(|s| !s.is_empty()) {
        safe.insert("expiresAt".to_string(), json!(expires_at));
    }
    if !conn.expiry_type.is_empty() {
        safe.insert("expiryType".to_string(), json!(conn.expiry_type));
    }
    if let Some(alert_days) = conn.alert_days {
        safe.insert("alertDays".to_string(), json!(alert_days));
    }
    if let Some(last_checked) = conn.last_checked.as_deref().filter(|s| !s.is_empty()) {
        safe.insert("lastChecked".to_string(), json!(last_checked));
    }
    if let Some(note) = conn.note.as_deref().filter(|s| !s.is_empty()) {
        safe.insert("note".to_string(), json!(note));
    }
    safe.insert(
        "expiryStatus".to_string(),
        json!(connection_expiry_status(
            conn.expires_at.as_deref(),
            conn.alert_days,
            now_ms,
        )),
    );
    if let Some(psd) = data.get("providerSpecificData").and_then(Value::as_object) {
        let out: Map<String, Value> = PROVIDER_SPECIFIC_FIELDS
            .iter()
            .filter_map(|field| {
                psd.get(*field)
                    .filter(|v| !v.is_null())
                    .map(|v| ((*field).to_string(), v.clone()))
            })
            .collect();
        if !out.is_empty() {
            safe.insert("providerSpecificData".to_string(), Value::Object(out));
        }
    }
    let media = is_connection_media_active(data);
    safe.insert("mediaEnabled".to_string(), json!(media));
    safe.insert("isMediaActive".to_string(), json!(media));
    let test_status = safe
        .get("testStatus")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let last_error = safe
        .get("lastError")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let cooldown = has_active_cooldown(data, now_ms);
    let effective = effective_status(conn.is_active, test_status, cooldown, last_error);
    safe.insert(
        "isEffectivelyActive".to_string(),
        json!(matches!(effective.as_str(), "active" | "success")),
    );
    safe.insert(
        "statusVariant".to_string(),
        json!(status_variant(conn.is_active, &effective)),
    );
    safe.insert("effectiveStatus".to_string(), json!(effective));
    Value::Object(safe)
}

/// `lastError` flattens to text: a map's `message`, else its
/// `error`, else the Go-marshaled map (sorted keys); model /
/// source ride along when present.
fn insert_last_error(safe: &mut Map<String, Value>, value: &Value) {
    if let Some(map) = value.as_object() {
        let text = ["message", "error"]
            .iter()
            .find_map(|key| {
                map.get(*key)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .map_or_else(|| go_marshal_sorted(value), str::to_string);
        safe.insert("lastError".to_string(), json!(text));
        for (from, to) in [("model", "lastErrorModel"), ("source", "lastErrorSource")] {
            if let Some(text) = map
                .get(from)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                safe.insert(to.to_string(), json!(text));
            }
        }
    } else if let Some(text) = value.as_str() {
        safe.insert("lastError".to_string(), json!(text));
    } else {
        safe.insert("lastError".to_string(), json!(go_value_string(value)));
    }
}

/// Go `fmt.Sprintf("%v", v)` for the scalar shapes a stored
/// `lastError` can carry.
fn go_value_string(value: &Value) -> String {
    match value {
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.as_f64().map_or_else(|| n.to_string(), |f| format!("{f}")),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(go_value_string)
                .collect::<Vec<_>>()
                .join(" ")
        ),
        _ => go_marshal_sorted(value),
    }
}

/// `json.Marshal` of a decoded map: keys sorted at every
/// level (Go maps marshal sorted; serde preserves order).
fn go_marshal_sorted(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let body: Vec<String> = entries
                .iter()
                .map(|(key, item)| {
                    format!(
                        "{}:{}",
                        Value::String((*key).clone()),
                        go_marshal_sorted(item)
                    )
                })
                .collect();
            format!("{{{}}}", body.join(","))
        }
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(go_marshal_sorted)
                .collect::<Vec<_>>()
                .join(",")
        ),
        other => other.to_string(),
    }
}

/// Long token-like names truncate (`maskName`): over 16
/// runes and containing a 32+ char token run.
fn mask_connection_name(name: &str) -> String {
    let token_run = name
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .any(|run| run.chars().count() >= 32);
    if name.chars().count() > 16 && token_run {
        format!("{}***", name.chars().take(8).collect::<String>())
    } else {
        name.to_string()
    }
}

/// Credential hint: `OAuth` access token first, then `apiKey`.
fn connection_secret_hint(data: &Map<String, Value>) -> Option<&str> {
    ["accessToken", "apiKey"].iter().find_map(|field| {
        data.get(*field)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    })
}

/// Mask keeping the exact rune length: first 6, bullets,
/// last 4; 12 or fewer runes is just `***`.
fn mask_connection_secret(secret: &str) -> String {
    let runes: Vec<char> = secret.chars().collect();
    if runes.len() <= 12 {
        return "***".to_string();
    }
    let prefix: String = runes[..6].iter().collect();
    let suffix: String = runes[runes.len() - 4..].iter().collect();
    format!("{prefix}{}{suffix}", "•".repeat(runes.len() - 10))
}

/// `ConnectionExpiryStatus`: unset/unparseable is `unknown`,
/// past is `expired`, inside the alert window (default 7
/// days) `expiring_soon`, else `active`.
fn connection_expiry_status(
    expires_at: Option<&str>,
    alert_days: Option<i64>,
    now_ms: i64,
) -> &'static str {
    let Some(expiry_ms) = expires_at
        .filter(|s| !s.is_empty())
        .and_then(parse_rfc3339_ms)
    else {
        return "unknown";
    };
    if now_ms >= expiry_ms {
        return "expired";
    }
    let days = alert_days.unwrap_or(7);
    if expiry_ms - now_ms <= days.saturating_mul(24 * 60 * 60 * 1000) {
        return "expiring_soon";
    }
    "active"
}

/// `IsConnectionMediaActive` (no service kind): false only
/// when a media flag is explicitly false or `disabledKinds`
/// carries `media`, at the top level or in
/// `providerSpecificData`.
fn is_connection_media_active(data: &Map<String, Value>) -> bool {
    fn flag_off(map: &Map<String, Value>) -> bool {
        ["mediaEnabled", "isMediaActive"].iter().any(|field| {
            map.get(*field)
                .and_then(parse_media_bool)
                .is_some_and(|enabled| !enabled)
        }) || kind_disabled(map.get("disabledKinds"))
    }
    if flag_off(data) {
        return false;
    }
    !data
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .is_some_and(flag_off)
}

pub(crate) fn parse_media_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_f64().map(|f| f != 0.0),
        Value::String(s) => match s.trim().to_lowercase().as_str() {
            "false" | "0" => Some(false),
            "true" | "1" => Some(true),
            _ => None,
        },
        _ => None,
    }
}

fn kind_disabled(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_array)
        .is_some_and(|kinds| kinds.iter().any(|k| k.as_str() == Some("media")))
}

/// Any unexpired `modelLock_*` / `rateLimitedUntil` stamp.
pub fn has_active_cooldown(data: &Map<String, Value>, now_ms: i64) -> bool {
    data.iter().any(|(key, value)| {
        (key == "rateLimitedUntil" || key.starts_with("modelLock_"))
            && value
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .and_then(parse_rfc3339_ms)
                .is_some_and(|until| now_ms < until)
    })
}

/// `EffectiveStatusWithError`: the toggle wins; an unprobed
/// (`""`/`unknown`) connection is active unless its stored
/// error/cooldown proves otherwise; error wording classifies
/// quota/throttle/permanent before the stale-marker recovery.
fn effective_status(is_active: i64, test_status: &str, cooldown: bool, last_error: &str) -> String {
    if is_active != 1 {
        return "disabled".to_string();
    }
    let mut status = test_status.trim().to_lowercase();
    if status == "unknown" {
        status.clear();
    }
    if status.is_empty() {
        if cooldown && looks_like(last_error, THROTTLE_WINDOW_PATTERNS) {
            return "rate_limited".to_string();
        }
        if looks_like(last_error, QUOTA_EXHAUSTED_PATTERNS) {
            return "quota_exhausted".to_string();
        }
        if cooldown && looks_like(last_error, RATE_LIMIT_PATTERNS) {
            return "rate_limited".to_string();
        }
        if looks_like(last_error, PERMANENT_FAILURE_PATTERNS) {
            return "unavailable".to_string();
        }
        if cooldown {
            return "unavailable".to_string();
        }
        return "active".to_string();
    }
    if cooldown && looks_like(last_error, THROTTLE_WINDOW_PATTERNS) {
        return "rate_limited".to_string();
    }
    if looks_like(last_error, QUOTA_EXHAUSTED_PATTERNS) {
        return "quota_exhausted".to_string();
    }
    if cooldown && looks_like(last_error, RATE_LIMIT_PATTERNS) {
        return "rate_limited".to_string();
    }
    if looks_like(last_error, PERMANENT_FAILURE_PATTERNS) {
        return "unavailable".to_string();
    }
    if status == "unavailable" && !cooldown {
        return "active".to_string();
    }
    // Any other stored status passes through verbatim.
    status
}

/// `StatusVariant`: success / warn (throttle) / error /
/// default buckets.
fn status_variant(is_active: i64, effective: &str) -> &'static str {
    if is_active != 1 {
        return "default";
    }
    match effective {
        "active" | "success" => "success",
        "rate_limited" => "warn",
        "error" | "expired" | "unavailable" | "quota_exhausted" | "reauth_required" => "error",
        _ => "default",
    }
}

fn looks_like(error_text: &str, patterns: &[&str]) -> bool {
    if error_text.is_empty() {
        return false;
    }
    let lower = error_text.to_lowercase();
    patterns.iter().any(|pattern| lower.contains(pattern))
}

const QUOTA_EXHAUSTED_PATTERNS: &[&str] = &[
    "monthly limit",
    "monthly quota",
    "per month limit",
    "per-month limit",
    "quota exceeded",
    "exceeded quota",
    "exceed quota",
    "exceeded your current quota",
    "insufficient quota",
    "insufficient balance",
    "insufficient credit",
    "billing cap",
    "credit exhausted",
    "credits exhausted",
    "out of credits",
    "no remaining credit",
    "hard limit",
    "plan limit",
    "resource exhausted",
    "individual quota reached",
    "enable overages",
    "billing required",
    "payment required",
    "balance=0",
    "frequency limit",
];

const RATE_LIMIT_PATTERNS: &[&str] = &[
    "rate limit",
    "rate_limit",
    "ratelimit",
    "too many requests",
    "resource_exhausted",
    "resource has been exhausted",
    "requests per minute",
    "rpm limit",
    "tpm limit",
    "tokens per minute",
    "requests per day",
    "rpd limit",
    "429",
];

const PERMANENT_FAILURE_PATTERNS: &[&str] = &[
    "invalid api key",
    "invalid_api_key",
    "invalid key",
    "apikey is invalid",
    "incorrect api key",
    "unauthorized",
    "authentication_error",
    "authentication failed",
    "permission denied",
    "access denied",
    "not authorized",
    "invalid_grant",
    "invalid_token",
    "token expired",
    "token has expired",
    "revoked",
    "no credentials",
    "account suspended",
    "account disabled",
    "not found",
    "this service has been disabled in this account",
    "tos_violation",
];

const THROTTLE_WINDOW_PATTERNS: &[&str] = &[
    "per minute",
    "per-minute",
    "per second",
    "per-second",
    "per hour",
    "requests per minute",
    "requests per second",
    "tokens per minute",
    "tokens per second",
    "rpm limit",
    "tpm limit",
    "rps limit",
    "too many requests",
];

/// The two synthetic keyless-lane connections, unsanitized.
/// `enabledModels` carries the lane's current catalog ids;
/// no credential is placed in `data`.
pub fn synthetic_connections(zen_ids: &[String], kilo_ids: &[String]) -> Vec<ConnectionInput> {
    let synthetic = |id: &str, name: &str, priority: i64, models: &[String]| ConnectionInput {
        id: id.to_string(),
        provider: id.to_string(),
        auth_type: "none".to_string(),
        name: Some(name.to_string()),
        email: None,
        priority: Some(priority),
        is_active: 1,
        created_at: String::new(),
        updated_at: String::new(),
        data: json!({
            "displayName": name,
            "providerSpecificData": { "enabledModels": models },
        }),
        expires_at: None,
        expiry_type: String::new(),
        alert_days: None,
        last_checked: None,
        note: None,
    };
    vec![
        synthetic("opencode", "OpenCode Free", 1, zen_ids),
        synthetic("kilocode", "Kilo Code", 2, kilo_ids),
    ]
}

/// `GET /api/connections`: bare array of sanitized rows.
pub fn connections_view(zen_ids: &[String], kilo_ids: &[String], now_ms: i64) -> Value {
    connections_view_state(&Map::new(), zen_ids, kilo_ids, now_ms)
}

/// Synthetic connections with persisted operator state
/// (raw `connectionState`, stub sweep) applied: isActive,
/// priority (list order follows it), name, note, expiry
/// registry, and the safe data fields a probe/update wrote.
pub fn synthetic_connections_state(
    raw: &Map<String, Value>,
    zen_ids: &[String],
    kilo_ids: &[String],
) -> Vec<ConnectionInput> {
    let mut connections = synthetic_connections(zen_ids, kilo_ids);
    for conn in &mut connections {
        let Some(state) = raw
            .get("connectionState")
            .and_then(Value::as_object)
            .and_then(|all| all.get(&conn.id))
            .and_then(Value::as_object)
        else {
            continue;
        };
        if let Some(active) = state.get("isActive").and_then(parse_media_bool) {
            conn.is_active = i64::from(active);
        }
        if let Some(priority) = state.get("priority").and_then(Value::as_i64) {
            conn.priority = Some(priority);
        }
        if let Some(name) = state
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
        {
            conn.name = Some(name.to_string());
        }
        if let Some(note) = state.get("note").and_then(Value::as_str) {
            conn.note = Some(note.to_string());
        }
        if let Some(kind) = state.get("expiryType").and_then(Value::as_str) {
            conn.expiry_type = kind.to_string();
        }
        if let Some(stamp) = state.get("expiresAt").and_then(Value::as_str) {
            conn.expires_at = Some(stamp.to_string());
        }
        if let Some(days) = state.get("alertDays").and_then(Value::as_i64) {
            conn.alert_days = Some(days);
        }
        if let Some(stamp) = state.get("lastChecked").and_then(Value::as_str) {
            conn.last_checked = Some(stamp.to_string());
        }
        if let Some(data) = conn.data.as_object_mut() {
            for field in [
                "displayName",
                "defaultModel",
                "testStatus",
                "lastError",
                "lastErrorAt",
                "assignedModel",
                "ignoreRateLimit",
                "allowPrivateNetworking",
                "proxyPoolId",
                "connectionProxyEnabled",
                "connectionProxyUrl",
                "connectionNoProxy",
            ] {
                if let Some(value) = state.get(field) {
                    data.insert(field.to_string(), value.clone());
                }
            }
            let psd = data
                .entry("providerSpecificData".to_string())
                .or_insert_with(|| json!({}));
            if let Some(psd) = psd.as_object_mut() {
                for field in [
                    "mediaEnabled",
                    "isMediaActive",
                    "disabledKinds",
                    "proxyPoolId",
                    "connectionProxyEnabled",
                    "connectionProxyUrl",
                    "connectionNoProxy",
                ] {
                    if let Some(value) = state.get(field) {
                        psd.insert(field.to_string(), value.clone());
                    }
                }
            }
            for field in ["mediaEnabled", "isMediaActive", "disabledKinds"] {
                if let Some(value) = state.get(field) {
                    data.insert(field.to_string(), value.clone());
                }
            }
        }
    }
    connections.sort_by_key(|conn| conn.priority.unwrap_or(i64::MAX));
    connections
}

/// `GET /api/connections` with operator state applied.
pub fn connections_view_state(
    raw: &Map<String, Value>,
    zen_ids: &[String],
    kilo_ids: &[String],
    now_ms: i64,
) -> Value {
    Value::Array(
        synthetic_connections_state(raw, zen_ids, kilo_ids)
            .iter()
            .map(|conn| sanitize_connection(conn, now_ms))
            .collect(),
    )
}

// ---------- provider catalog ----------

fn opencode_catalog_entry() -> Value {
    // Registry entry verbatim, plus `modelPrefix` backfilled
    // from GetProviderAlias ("oc"), as GetCatalogByCategory
    // does for every entry. `authType` is empty in the
    // registry and omitempty drops it.
    json!({
        "id": "opencode",
        "name": "OpenCode Free",
        "alias": "oc",
        "modelPrefix": "oc",
        "category": "free",
        "color": "#E87040",
        "icon": "terminal",
        "priority": 40,
        "noAuth": true,
        "serviceKinds": ["llm", "systemone"],
        "modelsFetcher": { "url": OPENCODE_FETCHER_URL, "type": "opencode-free" },
    })
}

fn kilocode_catalog_entry() -> Value {
    // Registry entry adapted to this router's keyless lane:
    // category oauth -> free, noAuth added; the rest (alias,
    // color, icon, website, notice, fetcher) is the registry
    // row, with `modelPrefix` backfilled ("kc").
    json!({
        "id": "kilocode",
        "name": "Kilo Code",
        "alias": "kc",
        "modelPrefix": "kc",
        "category": "free",
        "color": "#FF6B35",
        "icon": "code",
        "noAuth": true,
        "serviceKinds": ["llm"],
        "website": "https://kilocode.ai",
        "notice": { "signupUrl": "https://kilocode.ai" },
        "modelsFetcher": { "url": KILO_FETCHER_URL, "type": "openrouter-free" },
    })
}

/// `GET /api/providers/catalog`: the two free lanes under one
/// Free Tier section (Go folds `free` into that label),
/// both in `noAuth`, plus the kind vocabulary, category
/// order and reserved-prefix set from the Go constants.
pub fn catalog_view() -> Value {
    let providers = vec![opencode_catalog_entry(), kilocode_catalog_entry()];
    json!({
        "sections": [{
            "key": "free",
            "label": "Free Tier Providers",
            "count": providers.len(),
            "providers": providers,
        }],
        "noAuth": [opencode_catalog_entry(), kilocode_catalog_entry()],
        "kinds": {
            "llm": "LLM",
            "embedding": "Embedding",
            "image": "Text to Image",
            "imageToText": "Image to Text",
            "tts": "Text To Speech",
            "stt": "Speech To Text",
            "webSearch": "Web Search",
            "webFetch": "Web Fetch",
            "video": "Video",
            "music": "Music",
        },
        "categories": ["custom", "oauth", "freeTier", "free", "apikey", "webCookie"],
        "reservedPrefixes": RESERVED_PREFIXES,
    })
}

// ---------- providers/client ----------

/// `parsePositiveIntQuery`: a positive integer or the
/// fallback (Go `strconv.Atoi` after trimming).
pub fn parse_positive_int_query(value: &str, fallback: i64) -> i64 {
    value
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .unwrap_or(fallback)
}

/// Usage-supported provider order (`sortProviderConnections`
/// groups by it; unlisted providers sort after, by name).
const USAGE_SUPPORTED_PROVIDERS: [&str; 43] = [
    "agy-acp",
    "antigravity",
    "autoclaw",
    "claude",
    "clinepass",
    "cloudflare-ai",
    "codebuddy-cn",
    "codebuddy-intl",
    "codex",
    "commandcode",
    "commandcode-go",
    "commandcode-goat",
    "deeprelay",
    "deepseek",
    "gemini-cli",
    "gemini-web",
    "github",
    "glm",
    "glm-cn",
    "grok-cli",
    "groq",
    "kimi",
    "kiro",
    "minimax",
    "minimax-cn",
    "minimax-code",
    "minimax-code-global",
    "ollama",
    "opendesign",
    "free-pi",
    "freebuff",
    "opencode-acp",
    "opencode-go",
    "opencode-zen",
    "qoder",
    "qoder-cn",
    "qoder-team",
    "synthetic",
    "trae",
    "vercel-ai-gateway",
    "xiaomi-mimo",
    "zed",
    "zcode",
];

/// Query for `GET /api/providers/client` (already
/// URL-decoded; empty means the Go defaults).
pub struct ClientQuery<'a> {
    pub provider: &'a str,
    pub account_status: &'a str,
    pub sort: &'a str,
    pub page: &'a str,
    pub page_size: &'a str,
}

/// `GET /api/providers/client` over the synthetic
/// connections. Adaptation: both keyless lanes count as
/// usage-eligible (Go's eligibility list has neither, but
/// they are the only connections this router has, and the
/// quota tab should show them). Filters, sort, pagination
/// clamp and totals otherwise port the Go handler.
pub fn providers_client_view(
    zen_ids: &[String],
    kilo_ids: &[String],
    query: &ClientQuery<'_>,
    now_ms: i64,
) -> Value {
    providers_client_view_state(&Map::new(), zen_ids, kilo_ids, query, now_ms)
}

/// [`providers_client_view`] with operator state applied.
pub fn providers_client_view_state(
    raw: &Map<String, Value>,
    zen_ids: &[String],
    kilo_ids: &[String],
    query: &ClientQuery<'_>,
    now_ms: i64,
) -> Value {
    let provider_filter = if query.provider.is_empty() {
        "all"
    } else {
        query.provider
    };
    let account_status = if query.account_status.is_empty() {
        "all"
    } else {
        query.account_status
    };
    let page = parse_positive_int_query(query.page, 1);
    let page_size = parse_positive_int_query(query.page_size, 20).min(500);

    let eligible = synthetic_connections_state(raw, zen_ids, kilo_ids);
    let mut provider_options: Vec<String> = eligible.iter().map(|c| c.provider.clone()).collect();
    provider_options.sort();
    provider_options.dedup();
    let provider_filtered: Vec<&ConnectionInput> = eligible
        .iter()
        .filter(|c| provider_filter == "all" || c.provider == provider_filter)
        .collect();
    let mut account_filtered: Vec<&ConnectionInput> = provider_filtered
        .iter()
        .copied()
        .filter(|conn| {
            let sanitized = sanitize_connection(conn, now_ms);
            match account_status {
                "active" => sanitized["isEffectivelyActive"] == json!(true),
                "inactive" => sanitized["isEffectivelyActive"] != json!(true),
                "error" => sanitized["statusVariant"] == json!("error"),
                "cooldown" => conn
                    .data
                    .as_object()
                    .is_some_and(|data| has_active_cooldown(data, now_ms)),
                _ => true,
            }
        })
        .collect();
    // Go ignores sortMode beyond accepting it: grouping is
    // always usage-order, then priority, then name.
    let _ = query.sort;
    account_filtered.sort_by(|a, b| {
        let order = |provider: &str| {
            USAGE_SUPPORTED_PROVIDERS
                .iter()
                .position(|p| *p == provider)
                .unwrap_or(USAGE_SUPPORTED_PROVIDERS.len())
        };
        order(&a.provider)
            .cmp(&order(&b.provider))
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.priority.unwrap_or(0).cmp(&b.priority.unwrap_or(0)))
            .then_with(|| a.name.cmp(&b.name))
    });

    let total = i64::try_from(account_filtered.len()).unwrap_or(i64::MAX);
    let total_pages = if total > 0 {
        (total + page_size - 1) / page_size
    } else {
        1
    };
    let current_page = page.min(total_pages);
    let start = usize::try_from((current_page - 1) * page_size).unwrap_or(usize::MAX);
    let end = usize::try_from(current_page * page_size).unwrap_or(usize::MAX);
    let connections: Vec<Value> = account_filtered
        .iter()
        .skip(start.min(account_filtered.len()))
        .take(end.saturating_sub(start))
        .map(|conn| sanitize_connection(conn, now_ms))
        .collect();
    json!({
        "connections": connections,
        "providerOptions": provider_options,
        "pagination": {
            "page": current_page,
            "pageSize": page_size,
            "total": total,
            "totalPages": total_pages,
        },
        "totals": {
            "eligibleConnections": eligible.len(),
            "providerFilteredConnections": provider_filtered.len(),
        },
    })
}

// ---------- combos ----------

/// `GET /api/combos`: bare array; `models` is a JSON string
/// (the Go row shape), strategy resolves raw
/// `comboStrategies[name].strategy` over raw `comboStrategy`
/// over `"fallback"`. kind/customPrompt/matchRules come
/// from raw `comboMeta` (writes unit). Timestamps empty — the
/// config file records none.
pub fn combos_view(combos: &[Combo], raw: &Map<String, Value>) -> Value {
    let global_strategy = raw
        .get("comboStrategy")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    Value::Array(
        combos
            .iter()
            .map(|combo| {
                let strategy = raw
                    .get("comboStrategies")
                    .and_then(Value::as_object)
                    .and_then(|strategies| strategies.get(&combo.name))
                    .and_then(Value::as_object)
                    .and_then(|entry| entry.get("strategy"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or(global_strategy)
                    .unwrap_or("fallback");
                let meta = raw
                    .get("comboMeta")
                    .and_then(Value::as_object)
                    .and_then(|all| all.get(&combo.name))
                    .and_then(Value::as_object);
                let mut row = json!({
                    "id": combo.name,
                    "name": combo.name,
                    "models": Value::Array(
                        combo.models.iter().map(|m| json!(m)).collect::<Vec<_>>(),
                    )
                    .to_string(),
                    "strategy": strategy,
                    "createdAt": "",
                    "updatedAt": "",
                });
                if let Some(meta) = meta {
                    for key in ["kind", "customPrompt", "matchRules", "fallbackStatusCodes"] {
                        if let Some(value) = meta.get(key) {
                            row[key] = value.clone();
                        }
                    }
                }
                row
            })
            .collect(),
    )
}

// ---------- suggested models ----------

/// Which upstream filter a suggested-models request runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestedFilter {
    OpencodeFree,
    OpenRouterFree,
}

/// SSRF guard, stricter than Go's public-IP dialer: only the
/// two catalog fetcher URL+type pairs this router advertises
/// may be fetched, exactly as spelled. Anything else is not
/// fetched at all.
pub fn suggested_target(url: &str, filter_type: &str) -> Option<SuggestedFilter> {
    match (url, filter_type) {
        (OPENCODE_FETCHER_URL, "opencode-free") => Some(SuggestedFilter::OpencodeFree),
        (KILO_FETCHER_URL, "openrouter-free") => Some(SuggestedFilter::OpenRouterFree),
        _ => None,
    }
}

/// Go error envelope (`handlerutil.WriteJSONError` for 400).
pub fn error_view(message: &str) -> Value {
    json!({
        "error": {
            "message": message,
            "type": "invalid_request_error",
            "code": "bad_request",
        }
    })
}

/// Model list out of a fetched catalog payload: `data`, else
/// `models`, else a bare array; non-object entries drop.
pub fn suggested_models_from_payload(payload: &Value) -> Vec<Value> {
    let raw = match payload {
        Value::Object(obj) => obj
            .get("data")
            .and_then(Value::as_array)
            .or_else(|| obj.get("models").and_then(Value::as_array)),
        Value::Array(items) => Some(items),
        _ => None,
    };
    raw.map_or_else(Vec::new, |items| {
        items
            .iter()
            .filter(|item| item.is_object())
            .cloned()
            .collect()
    })
}

fn model_string(model: &Value, key: &str) -> String {
    model
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `filterOpencodeFree`: `-free` suffix or the known-free
/// table (`big-pickle`), minus the dead id.
pub fn filter_opencode_free(models: &[Value]) -> Vec<Value> {
    models
        .iter()
        .filter_map(|model| {
            let id = model_string(model, "id");
            if id.is_empty() || id == "deepseek-v4-flash-free" {
                return None;
            }
            (id.ends_with("-free") || id == "big-pickle")
                .then(|| json!({ "id": id.clone(), "name": id }))
        })
        .collect()
}

/// `filterOpenRouterFree`: zero prompt/completion pricing
/// and a 200k+ context, largest context first.
pub fn filter_openrouter_free(models: &[Value]) -> Vec<Value> {
    let mut out: Vec<(i64, Value)> = models
        .iter()
        .filter_map(|model| {
            let context = model.get("context_length").and_then(Value::as_f64)?;
            if context < 200_000.0 {
                return None;
            }
            let pricing = model.get("pricing").and_then(Value::as_object)?;
            if pricing.get("prompt").and_then(Value::as_str) != Some("0")
                || pricing.get("completion").and_then(Value::as_str) != Some("0")
            {
                return None;
            }
            #[allow(clippy::cast_possible_truncation)] // Go int64(float64)
            let context_length = context as i64;
            Some((
                context_length,
                json!({
                    "id": model_string(model, "id"),
                    "name": model_string(model, "name"),
                    "contextLength": context_length,
                }),
            ))
        })
        .collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.0));
    out.into_iter().map(|(_, value)| value).collect()
}

// ---------- misc reads ----------

/// `GET /api/version`: no update check runs here, so latest
/// is current and the download fields are empty. `os`/`arch`
/// use Go spellings (`darwin`, `amd64`, `arm64`).
pub fn version_view(current: &str, os: &str, arch: &str, now_ms: i64) -> Value {
    json!({
        "currentVersion": current,
        "latestVersion": current,
        "hasUpdate": false,
        "downloadUrl": "",
        "releaseNotes": "",
        "goVersion": "",
        "os": match os {
            "macos" => "darwin",
            other => other,
        },
        "arch": match arch {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            other => other,
        },
        "checkedAt": format_rfc3339(now_ms),
    })
}

// ---------- time ----------

/// Days since 1970-01-01 for a civil date (Howard Hinnant's
/// algorithm, as in `activity`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// UTC RFC3339 (`2026-12-22T05:44:02Z`) for an epoch-ms
/// instant; Go `time.RFC3339` on a UTC time.
pub fn format_rfc3339(now_ms: i64) -> String {
    let days = now_ms.div_euclid(86_400_000);
    let day_ms = now_ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let (hour, minute, second) = (
        day_ms / 3_600_000,
        day_ms % 3_600_000 / 60_000,
        day_ms % 60_000 / 1000,
    );
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Parse an RFC3339 timestamp to epoch ms. Accepts the Go
/// `time.RFC3339`/`RFC3339Nano` shape: `T` separator,
/// optional fractional seconds, `Z` or `±HH:MM` offset.
pub fn parse_rfc3339_ms(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<i64> { text.get(range)?.parse().ok() };
    if bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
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
    let mut rest = &text[19..];
    let mut frac_ms = 0_i64;
    if let Some(stripped) = rest.strip_prefix('.') {
        let digits: String = stripped.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return None;
        }
        let mut padded = digits.clone();
        while padded.len() < 3 {
            padded.push('0');
        }
        frac_ms = padded[..3].parse().ok()?;
        rest = &stripped[digits.len()..];
    }
    let offset_ms = if rest == "Z" {
        0
    } else {
        let sign = match rest.as_bytes().first() {
            Some(b'+') => 1_i64,
            Some(b'-') => -1,
            _ => return None,
        };
        if rest.len() != 6 || rest.as_bytes()[3] != b':' {
            return None;
        }
        let hours: i64 = rest[1..3].parse().ok()?;
        let minutes: i64 = rest[4..6].parse().ok()?;
        if hours > 23 || minutes > 59 {
            return None;
        }
        sign * (hours * 60 + minutes) * 60_000
    };
    let month_u = u32::try_from(month).ok()?;
    let day_u = u32::try_from(day).ok()?;
    // Reject overflowed civil dates (Feb 31) the way Go does.
    if civil_from_days(days_from_civil(year, month_u, day_u)) != (year, month_u, day_u) {
        return None;
    }
    Some(
        days_from_civil(year, month_u, day_u) * 86_400_000
            + (hour * 3600 + minute * 60 + second) * 1000
            + frac_ms
            - offset_ms,
    )
}

/// Whether a candidate node prefix is reserved (canonical
/// id or resolution alias, case-insensitive).
pub fn is_reserved_prefix(prefix: &str) -> bool {
    RESERVED_PREFIXES.contains(&prefix.trim().to_ascii_lowercase().as_str())
}

/// Reserved provider prefixes (`ReservedProviderPrefixes`):
/// every canonical provider id plus every resolution alias,
/// sorted. Embedded as data — the set is a package literal
/// in Go and only changes with the registry.
const RESERVED_PREFIXES: &[&str] = &[
    "aai",
    "af",
    "ag",
    "agcpy",
    "agnes",
    "agnes-ai",
    "agy-acp",
    "ali",
    "ali-tp",
    "alicode",
    "alicode-intl",
    "alii",
    "alims-intl",
    "alitp",
    "alitp-intl",
    "ant",
    "anthropic",
    "antigravity",
    "api-airforce",
    "ark",
    "assemblyai",
    "atlara",
    "atmo",
    "atmorouter",
    "atria",
    "atria-asi",
    "au",
    "autoclaw",
    "aws-bedrock",
    "aws-polly",
    "az",
    "azure",
    "b-ai",
    "bai",
    "baidu",
    "bazaarlink",
    "bb",
    "bedrock",
    "bedrock-grok",
    "bedrock-xai",
    "bfl",
    "black-forest-labs",
    "blackbox",
    "bluesminds",
    "bm",
    "bpm",
    "br",
    "brave",
    "brave-search",
    "brx",
    "byteplus",
    "bzl",
    "cartesia",
    "cb",
    "cbai",
    "cbcn",
    "cc",
    "cd",
    "cerebras",
    "cf",
    "cgt",
    "ch",
    "chatgpt",
    "chatgpt-plan",
    "chutes",
    "cl",
    "claude",
    "cline",
    "clinepass",
    "cloudflare-ai",
    "cmc",
    "cmc-go",
    "cmc-goat",
    "codebuddy-cn",
    "codebuddy-intl",
    "codex",
    "cohere",
    "comfyui",
    "commandcode",
    "commandcode-go",
    "commandcode-goat",
    "coqui",
    "cp",
    "cu",
    "cursor",
    "cx",
    "dahl",
    "dahl-inference",
    "daoxe",
    "deepgram",
    "deeprelay",
    "deepseek",
    "deepseek-web",
    "desearch",
    "devin-cli",
    "dg",
    "dr",
    "drex",
    "ds",
    "ds-web",
    "dv",
    "dx",
    "edge-tts",
    "el",
    "elevenlabs",
    "exa",
    "fal",
    "fal-ai",
    "fb",
    "featherless",
    "firecrawl",
    "fireworks",
    "fish",
    "fish-audio",
    "fl",
    "fp",
    "free-pi",
    "freebuff",
    "freepi",
    "fw",
    "gaip",
    "gb",
    "gc",
    "gcli",
    "gemini",
    "gemini-cli",
    "gemini-web",
    "gh",
    "github",
    "gitlab",
    "gl",
    "glm",
    "glm-cn",
    "glmcn",
    "google-ai-plan",
    "google-pse",
    "google-tts",
    "gpse",
    "gq",
    "grok-build",
    "grok-cli",
    "grok-web",
    "groq",
    "gw",
    "gweb",
    "hc",
    "hcnsec",
    "helbi",
    "hf",
    "huggingface",
    "hunyuan",
    "hyp",
    "hyperbolic",
    "if",
    "iflow",
    "inworld",
    "jina",
    "jina-ai",
    "jina-reader",
    "kc",
    "keenable",
    "kenari",
    "kgw",
    "ki",
    "kilo-gateway",
    "kilocode",
    "kimchi",
    "kimi",
    "kimi-coding",
    "kiro",
    "km",
    "kr",
    "linkup",
    "llm7",
    "local-device",
    "marscode",
    "megaseek",
    "meta-model-api",
    "mimo",
    "mimo-free",
    "minimax",
    "minimax-cn",
    "minimax-code",
    "minimax-code-global",
    "mistral",
    "mm",
    "mmc",
    "mmf",
    "mmg",
    "morph",
    "muse",
    "muse-ai",
    "muse-code",
    "muse-subscription",
    "nace",
    "nan",
    "nanobanana",
    "nb",
    "ne",
    "nebius",
    "nodecode",
    "nous",
    "nous-portal",
    "nous-research",
    "ns",
    "nv",
    "nvidia",
    "oa",
    "oad",
    "oc",
    "ocacp",
    "ocg",
    "ocz",
    "od",
    "ollama",
    "ollama-local",
    "ollama-search",
    "openadapter",
    "openai",
    "opencode",
    "opencode-acp",
    "opencode-go",
    "opencode-zen",
    "opendesign",
    "openrouter",
    "or",
    "orca",
    "orcarouter",
    "pa",
    "perplexity",
    "perplexity-agent",
    "perplexity-web",
    "playht",
    "polly",
    "poolside",
    "pplx",
    "pplx-agent",
    "pplx-responses",
    "ps",
    "pw",
    "qc",
    "qctp",
    "qd",
    "qdcn",
    "qdteam",
    "qianfan",
    "qoder",
    "qoder-cn",
    "qoder-team",
    "qwen-cloud",
    "qwencloud",
    "rc",
    "recraft",
    "runcrate",
    "runway",
    "runwayml",
    "samba",
    "sambanova",
    "sdwebui",
    "searchapi",
    "searxng",
    "sensenova",
    "sensenova-intl",
    "serper",
    "siliconflow",
    "siwc",
    "sp",
    "specstream",
    "stability",
    "stability-ai",
    "sumopod",
    "syn",
    "synthetic",
    "synthetic-new",
    "systemone",
    "tavily",
    "tencent",
    "tencent-workbuddy",
    "tg",
    "th",
    "thh",
    "tinyfish",
    "together",
    "tokenharbor",
    "tokenrouter",
    "topaz",
    "tortoise",
    "totu",
    "totu-ai",
    "tr",
    "trae",
    "uc",
    "uc-web",
    "v1m",
    "vali",
    "venice",
    "veo-free",
    "veoaifree-web",
    "vercel",
    "vercel-ai-gateway",
    "vertex",
    "vertex-partner",
    "vn",
    "volcengine-ark",
    "voyage",
    "voyage-ai",
    "vx",
    "vxp",
    "wb",
    "windsurf",
    "work-buddy",
    "workbuddy",
    "ws",
    "xai",
    "xiaomi-mimo",
    "xiaomi-tokenplan",
    "xmtp",
    "xq",
    "xquik",
    "youcom",
    "zai-search",
    "zcode",
    "zd",
    "zed",
];

#[cfg(test)]
mod tests {
    use super::*;
    use router_core::config_store::{Plugin, PluginsConfig};

    fn plugins() -> PluginsConfig {
        let plugin = |enabled: bool, level: &str| Plugin {
            enabled,
            level: level.to_string(),
        };
        PluginsConfig {
            rtk: plugin(true, "lite"),
            caveman: plugin(true, "ultra"),
            ponytail: plugin(false, "full"),
            adhd: plugin(true, "full"),
            antislop: plugin(false, "full"),
        }
    }

    fn raw(value: &Value) -> Map<String, Value> {
        value.as_object().expect("object").clone()
    }

    #[test]
    fn settings_view_rtk_default_false_matches_effective() {
        // T1b device anomaly: fresh settings must read
        // rtkEnabled false, matching doctor/effective
        // default-off (UI defaults fixed to false likewise).
        let view = settings_view(
            &Map::new(),
            &router_core::config_store::normalize_plugins(None),
            &crate::auth::AuthSnapshot {
                state: crate::auth::SetupState::Off,
                fresh: false,
                has_password: false,
            },
            false,
        );
        assert_eq!(view["rtkEnabled"], json!(false));
        assert_eq!(view["guardrailsEnabled"], json!(false));
    }

    #[test]
    fn settings_overlay_strips_secrets_and_round_trips_unknown() {
        let view = settings_view(
            &raw(&json!({
                "password": "hash",
                "oidcClientSecret": "s1",
                "webhookSecret": "s2",
                "ssoLastTestOk": true,
                "kiloApiKey": "s3",
                "mitmSudoEncrypted": "synthetic-mitm",
                "authToken": "synthetic-auth",
                "nested": { "apiKey": "synthetic-nested", "keep": 1 },
                "providerOverrides": { "kilocode": { "headers": { "x-api-key": "synthetic-override", "X-Custom": "1" } } },
                "localUpstreams": [{ "name": "x", "apiKey": "s4" }],
                "requireLogin": true,
                "customField": { "nested": [1, 2] },
                "navVisibility": { "hidden": ["Quota", "settings", "quota", "bad id!"], "order": ["settings", "quota"] },
                "displayCurrency": { "code": "idr", "rates": { "IDR": 16400.0, "bad": -1 }, "showBoth": true, "updatedAt": "2026-12-22T00:00:00Z" },
                "appName": "  My Router  ",
                "appLogoUrl": "http://insecure.example/logo.png",
            })),
            &plugins(),
            &crate::auth::AuthSnapshot {
                state: crate::auth::SetupState::Off,
                fresh: false,
                has_password: false,
            },
            false,
        );
        let text = view.to_string();
        for secret in [
            "hash",
            "s1",
            "s2",
            "s3",
            "s4",
            "localUpstreams",
            "synthetic-mitm",
            "synthetic-auth",
            "synthetic-nested",
            "synthetic-override",
        ] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        assert_eq!(view["customField"], json!({ "nested": [1, 2] }));
        assert_eq!(view["nested"], json!({ "keep": 1 }));
        assert!(text.contains("X-Custom"));
        assert_eq!(view["rtkEnabled"], json!(true));
        assert_eq!(view["rtkIntensity"], json!("minimal"));
        assert_eq!(view["cavemanEnabled"], json!(true));
        assert_eq!(view["cavemanLevel"], json!("ultra"));
        assert_eq!(view["ponytailEnabled"], json!(false));
        assert_eq!(view["ponytailLevel"], json!("full"));
        assert_eq!(view["adhdEnabled"], json!(true));
        assert_eq!(view["requireApiKey"], json!(false));
        assert_eq!(view["requireLogin"], json!(false));
        assert_eq!(view["hasPassword"], json!(false));
        assert_eq!(
            view["navVisibility"],
            json!({ "hidden": ["quota"], "order": ["settings", "quota"] })
        );
        assert_eq!(
            view["displayCurrency"],
            json!({
                "code": "IDR",
                "rates": { "IDR": 16400 },
                "showBoth": true,
                "updatedAt": "2026-12-22T00:00:00Z",
            })
        );
        assert_eq!(view["appName"], json!("My Router"));
        assert!(view.get("appLogoUrl").is_none());
    }

    #[test]
    fn settings_fresh_is_overlay_only() {
        let view = settings_view(
            &Map::new(),
            &plugins(),
            &crate::auth::AuthSnapshot {
                state: crate::auth::SetupState::On,
                fresh: false,
                has_password: true,
            },
            true,
        );
        assert_eq!(view["requireLogin"], json!(true));
        assert_eq!(view["requireApiKey"], json!(true));
        assert_eq!(view["hasPassword"], json!(true));
        assert!(view.get("navVisibility").is_none());
        assert!(view.get("displayCurrency").is_none());
    }

    #[test]
    fn connections_shape_and_no_key_material() {
        let zen = vec!["big-pickle".to_string(), "mimo-free".to_string()];
        let view = connections_view(&zen, &[], 1_700_000_000_000);
        let rows = view.as_array().expect("array");
        assert_eq!(rows.len(), 2);
        let first = &rows[0];
        assert_eq!(first["id"], json!("opencode"));
        assert_eq!(first["provider"], json!("opencode"));
        assert_eq!(first["authType"], json!("none"));
        assert_eq!(first["name"], json!("OpenCode Free"));
        assert_eq!(first["displayName"], json!("OpenCode Free"));
        assert_eq!(first["priority"], json!(1));
        assert_eq!(first["isActive"], json!(1));
        assert_eq!(first["createdAt"], json!(""));
        assert_eq!(
            first["providerSpecificData"]["enabledModels"],
            json!(["big-pickle", "mimo-free"])
        );
        assert_eq!(first["expiryStatus"], json!("unknown"));
        assert_eq!(first["mediaEnabled"], json!(true));
        assert_eq!(first["isMediaActive"], json!(true));
        assert_eq!(first["effectiveStatus"], json!("active"));
        assert_eq!(first["isEffectivelyActive"], json!(true));
        assert_eq!(first["statusVariant"], json!("success"));
        assert!(first.get("apiKeyMasked").is_none());
        let second = &rows[1];
        assert_eq!(second["id"], json!("kilocode"));
        assert_eq!(second["priority"], json!(2));
        assert_eq!(second["providerSpecificData"]["enabledModels"], json!([]));
        assert!(!view.to_string().contains("apiKey"));
    }

    #[test]
    fn sanitize_masks_secret_and_filters_data() {
        let conn = ConnectionInput {
            id: "c1".to_string(),
            provider: "opencode".to_string(),
            auth_type: "apikey".to_string(),
            name: Some("n".to_string()),
            email: None,
            priority: None,
            is_active: 1,
            created_at: String::new(),
            updated_at: String::new(),
            data: json!({
                "apiKey": "sk-1234567890abcdef",
                "refreshToken": "never",
                "testStatus": "unavailable",
                "lastError": { "message": "quota exceeded", "model": "m1" },
                "providerSpecificData": { "enabledModels": ["a"], "secretField": "never" },
            }),
            expires_at: None,
            expiry_type: String::new(),
            alert_days: None,
            last_checked: None,
            note: None,
        };
        let view = sanitize_connection(&conn, 1_700_000_000_000);
        let text = view.to_string();
        assert!(!text.contains("never"), "{text}");
        assert!(!text.contains("sk-1234567890abcdef"), "{text}");
        assert_eq!(view["apiKeyMasked"], json!("sk-123•••••••••cdef"));
        assert_eq!(view["lastError"], json!("quota exceeded"));
        assert_eq!(view["lastErrorModel"], json!("m1"));
        assert_eq!(view["effectiveStatus"], json!("quota_exhausted"));
        assert_eq!(view["statusVariant"], json!("error"));
        assert_eq!(
            view["providerSpecificData"],
            json!({ "enabledModels": ["a"] })
        );
    }

    #[test]
    fn catalog_shape() {
        let view = catalog_view();
        let sections = view["sections"].as_array().expect("sections");
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0]["key"], json!("free"));
        assert_eq!(sections[0]["label"], json!("Free Tier Providers"));
        assert_eq!(sections[0]["count"], json!(2));
        let providers = sections[0]["providers"].as_array().expect("providers");
        assert_eq!(providers[0]["id"], json!("opencode"));
        assert_eq!(providers[0]["modelPrefix"], json!("oc"));
        assert_eq!(providers[0]["priority"], json!(40));
        assert_eq!(
            providers[0]["modelsFetcher"],
            json!({ "url": OPENCODE_FETCHER_URL, "type": "opencode-free" })
        );
        assert_eq!(providers[1]["id"], json!("kilocode"));
        assert_eq!(providers[1]["category"], json!("free"));
        assert_eq!(providers[1]["noAuth"], json!(true));
        assert_eq!(providers[1]["modelPrefix"], json!("kc"));
        assert_eq!(view["noAuth"].as_array().map(Vec::len), Some(2));
        assert_eq!(view["kinds"]["llm"], json!("LLM"));
        assert_eq!(
            view["categories"],
            json!(["custom", "oauth", "freeTier", "free", "apikey", "webCookie"])
        );
        let reserved = view["reservedPrefixes"].as_array().expect("reserved");
        assert!(reserved.contains(&json!("oc")));
        assert!(reserved.contains(&json!("kilocode")));
        let mut sorted = reserved.clone();
        sorted.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        assert_eq!(*reserved, sorted);
    }

    #[test]
    fn combos_mapping_and_strategy_precedence() {
        let combos = vec![
            Combo {
                name: "fast".to_string(),
                models: vec!["big-pickle".to_string(), "kc/free".to_string()],
            },
            Combo {
                name: "slow".to_string(),
                models: vec!["big-pickle".to_string()],
            },
        ];
        let view = combos_view(
            &combos,
            &raw(&json!({
                "comboStrategy": "round-robin",
                "comboStrategies": { "fast": { "strategy": "sticky" } },
            })),
        );
        let rows = view.as_array().expect("array");
        assert_eq!(rows[0]["id"], json!("fast"));
        assert_eq!(rows[0]["models"], json!(r#"["big-pickle","kc/free"]"#));
        assert_eq!(rows[0]["strategy"], json!("sticky"));
        assert_eq!(rows[1]["strategy"], json!("round-robin"));
        assert_eq!(rows[0]["createdAt"], json!(""));
        assert!(rows[0].get("kind").is_none());
        assert!(rows[0].get("customPrompt").is_none());
        let fallback = combos_view(&combos, &Map::new());
        assert_eq!(fallback[0]["strategy"], json!("fallback"));
    }

    #[test]
    fn client_pagination_and_filters() {
        let query = |provider: &'static str,
                     account_status: &'static str,
                     page: &'static str,
                     page_size: &'static str| ClientQuery {
            provider,
            account_status,
            sort: "",
            page,
            page_size,
        };
        let zen = vec!["big-pickle".to_string()];
        let view = providers_client_view(&zen, &[], &query("", "", "", ""), 0);
        assert_eq!(view["providerOptions"], json!(["kilocode", "opencode"]));
        assert_eq!(
            view["pagination"],
            json!({ "page": 1, "pageSize": 20, "total": 2, "totalPages": 1 })
        );
        assert_eq!(
            view["totals"],
            json!({ "eligibleConnections": 2, "providerFilteredConnections": 2 })
        );
        // Page beyond the end clamps to the last page.
        let view = providers_client_view(&zen, &[], &query("", "", "9", "1"), 0);
        assert_eq!(view["pagination"]["page"], json!(2));
        assert_eq!(view["pagination"]["totalPages"], json!(2));
        assert_eq!(view["connections"].as_array().map(Vec::len), Some(1));
        // Provider filter narrows totals; pageSize caps at 500.
        let view = providers_client_view(&zen, &[], &query("opencode", "", "1", "9999"), 0);
        assert_eq!(view["pagination"]["pageSize"], json!(500));
        assert_eq!(view["pagination"]["total"], json!(1));
        assert_eq!(view["totals"]["providerFilteredConnections"], json!(1));
        assert_eq!(view["connections"][0]["provider"], json!("opencode"));
        // Both lanes are effectively active.
        let view = providers_client_view(&zen, &[], &query("", "inactive", "", ""), 0);
        assert_eq!(view["pagination"]["total"], json!(0));
        assert_eq!(view["pagination"]["totalPages"], json!(1));
        assert_eq!(view["connections"], json!([]));
        // Garbage paging falls back like Go.
        assert_eq!(parse_positive_int_query("x", 7), 7);
        assert_eq!(parse_positive_int_query("0", 7), 7);
        assert_eq!(parse_positive_int_query(" 3 ", 7), 3);
    }

    #[test]
    fn suggested_filters_and_allowlist() {
        assert_eq!(
            suggested_target(OPENCODE_FETCHER_URL, "opencode-free"),
            Some(SuggestedFilter::OpencodeFree)
        );
        assert_eq!(
            suggested_target(KILO_FETCHER_URL, "openrouter-free"),
            Some(SuggestedFilter::OpenRouterFree)
        );
        // Crossed pairs and anything else never fetch.
        assert_eq!(
            suggested_target(OPENCODE_FETCHER_URL, "openrouter-free"),
            None
        );
        assert_eq!(
            suggested_target("https://example.com/models", "opencode-free"),
            None
        );
        assert_eq!(
            error_view("Missing url or type"),
            json!({ "error": {
                "message": "Missing url or type",
                "type": "invalid_request_error",
                "code": "bad_request",
            }})
        );

        let models = suggested_models_from_payload(&json!({ "data": [
            { "id": "big-pickle" },
            { "id": "mimo-v2.5-free" },
            { "id": "deepseek-v4-flash-free" },
            { "id": "gpt-5" },
            { "id": "" },
            "junk",
        ]}));
        assert_eq!(
            filter_opencode_free(&models),
            vec![
                json!({ "id": "big-pickle", "name": "big-pickle" }),
                json!({ "id": "mimo-v2.5-free", "name": "mimo-v2.5-free" }),
            ]
        );

        let models = suggested_models_from_payload(&json!({ "data": [
            { "id": "a/free", "name": "A", "context_length": 262_144,
              "pricing": { "prompt": "0", "completion": "0" } },
            { "id": "b/free", "name": "B", "context_length": 1_000_000,
              "pricing": { "prompt": "0", "completion": "0" } },
            { "id": "c/paid", "name": "C", "context_length": 1_000_000,
              "pricing": { "prompt": "0.1", "completion": "0" } },
            { "id": "d/small", "name": "D", "context_length": 128_000,
              "pricing": { "prompt": "0", "completion": "0" } },
        ]}));
        let filtered = filter_openrouter_free(&models);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0]["id"], json!("b/free"));
        assert_eq!(filtered[0]["contextLength"], json!(1_000_000));
        assert_eq!(filtered[1]["id"], json!("a/free"));
    }

    #[test]
    fn version_and_health_shapes() {
        let view = version_view("0.1.0", "macos", "aarch64", 1_767_225_600_000);
        assert_eq!(view["currentVersion"], json!("0.1.0"));
        assert_eq!(view["latestVersion"], json!("0.1.0"));
        assert_eq!(view["hasUpdate"], json!(false));
        assert_eq!(view["os"], json!("darwin"));
        assert_eq!(view["arch"], json!("arm64"));
        assert_eq!(view["checkedAt"], json!("2026-01-01T00:00:00Z"));
        let view = version_view("0.1.0", "linux", "x86_64", 0);
        assert_eq!(view["os"], json!("linux"));
        assert_eq!(view["arch"], json!("amd64"));
        assert_eq!(view["checkedAt"], json!("1970-01-01T00:00:00Z"));
    }

    #[test]
    fn rfc3339_round_trip_and_rejects() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_ms("2026-01-01T07:00:00+07:00"),
            Some(1_767_225_600_000)
        );
        assert_eq!(
            parse_rfc3339_ms("2026-01-01T00:00:00.500Z"),
            Some(1_767_225_600_500)
        );
        assert_eq!(parse_rfc3339_ms("2026-02-31T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-01-01 00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("junk"), None);
        assert_eq!(format_rfc3339(1_767_225_600_000), "2026-01-01T00:00:00Z");
    }
}
