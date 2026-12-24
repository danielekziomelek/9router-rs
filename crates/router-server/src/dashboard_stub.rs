//! Dashboard stub-sweep cores: the visible-UI `/api/*` routes
//! that had no handler yet, porting 9router-go's dashboard
//! handlers (`connections_update.go`, `connections_manage.go`,
//! `provider_nodes_validate.go`, `provider_node_availability.go`,
//! `provider_overrides.go`, `model_caps_override.go`,
//! `notifications.go`, `models_sync.go`,
//! `live_catalog_refresh.go`, `currency.go`,
//! `database_maintenance.go`, `usage_retention.go`,
//! `settings_database.go`, `logo_upload.go`, `tunnel.go`,
//! media `model_test_ping.go` / `combo_test_models.go`) onto
//! this router's `config.json` raw map. Same framework-thin
//! pattern as [`crate::dashboard_writes`]: pure
//! request + raw map -> (status, body, new raw map), with
//! network/filesystem/probe work at the `lib.rs` edge.
//! Recording ops ride `dashboard_writes::apply_write_json`.
//!
//! Scope decisions where this router differs:
//! - Zen + Kilo free only, auth off. Custom/key providers,
//!   proxy pools, tunnels, self-update/shutdown and keys are
//!   named gaps: explicit 501 refusals in Go's error
//!   envelope, never fake success. Provider-node
//!   validate/availability still run Go's pure validation
//!   (SSRF/metadata/private guards) because the Add Custom
//!   form calls them before any create could be refused.
//! - The two synthetic connections (`opencode`, `kilocode`)
//!   gain persisted operator state under raw
//!   `connectionState`; header overrides under raw
//!   `providerOverrides`; caps overrides under raw
//!   `modelCapsOverrides`; notifications under raw
//!   `notifications`.
//! - Provider header overrides apply to the Kilo upstream
//!   only. The Zen lane must NOT apply them: its identity is
//!   the exact Bun fingerprint/identity header set, and an
//!   operator header would break that parity.

use serde_json::{Map, Value, json};

use crate::dashboard_api::{format_rfc3339, parse_media_bool, parse_rfc3339_ms};
use crate::dashboard_writes::{WriteOutcome, error, ok, ok_no_write};

/// Named-gap refusal message for custom/key provider work.
pub const CUSTOM_GAP: &str =
    "custom and key-based providers are not in the Zen/Kilo-free scope of this router";
/// Named-gap refusal message for proxy-pool work.
pub const PROXY_GAP: &str = "proxy pools are not in the Zen/Kilo-free scope of this router";
/// Named-gap refusal message for tunnel work.
pub const TUNNEL_GAP: &str = "tunnel infrastructure is not implemented yet";

/// Named-gap refusal message for self-update/shutdown.
pub const VERSION_GAP: &str = "self-update and remote shutdown are not implemented yet";

/// Explicit named-gap refusal (501, Go error envelope).
#[must_use]
pub fn gap(message: &str) -> WriteOutcome {
    error(501, message)
}

fn parse_object(body: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// Go typed-struct decode: a `null` body decodes to the zero
/// struct, not an error.
fn parse_object_or_null(body: &str) -> Option<Map<String, Value>> {
    if body.trim() == "null" {
        return Some(Map::new());
    }
    parse_object(body)
}

/// Go typed-struct decode rejects a present non-string field.
fn typed_string_fields(payload: &Map<String, Value>, fields: &[&str]) -> bool {
    fields.iter().all(|field| {
        matches!(
            payload.get(*field),
            None | Some(Value::Null | Value::String(_))
        )
    })
}

fn raw_object_mut<'a>(raw: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    if !matches!(raw.get(key), Some(Value::Object(_))) {
        raw.insert(key.to_string(), Value::Object(Map::new()));
    }
    match raw.get_mut(key) {
        Some(Value::Object(map)) => map,
        _ => unreachable!("just inserted an object"),
    }
}

/// Go `providers.ResolveAlias` for the two lanes this router
/// serves; any other spelling is its own canonical id.
#[must_use]
pub fn canonical_provider(provider: &str) -> String {
    match provider.trim() {
        "oc" => "opencode".to_string(),
        "kc" => "kilocode".to_string(),
        other => other.to_string(),
    }
}

/// Percent-decode one path segment (Go `url.PathUnescape`
/// with the raw segment as fallback), trimmed.
#[must_use]
pub fn unescape_segment(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_or_else(|_| raw.trim().to_string(), |s| s.trim().to_string())
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

// ---------- connections ----------

/// The synthetic connection ids, in default priority order.
pub const SYNTHETIC_IDS: [&str; 2] = ["opencode", "kilocode"];

fn connection_state<'a>(raw: &'a Map<String, Value>, id: &str) -> Option<&'a Map<String, Value>> {
    raw.get("connectionState")
        .and_then(Value::as_object)
        .and_then(|state| state.get(id))
        .and_then(Value::as_object)
}

/// Effective `(is_active, priority)` for one synthetic lane.
#[must_use]
pub fn connection_flags(raw: &Map<String, Value>, id: &str) -> (bool, i64) {
    let default_priority = if id == "kilocode" { 2 } else { 1 };
    let state = connection_state(raw, id);
    let is_active = state
        .and_then(|s| s.get("isActive"))
        .and_then(parse_media_bool)
        .unwrap_or(true);
    let priority = state
        .and_then(|s| s.get("priority"))
        .and_then(Value::as_i64)
        .unwrap_or(default_priority);
    (is_active, priority)
}

/// `PUT /api/connections/{id}` (+ `/api/providers/{id}` alias)
/// for the synthetic lanes: Go's field set where it is
/// meaningful keyless (name/priority/isActive/note/expiry/
/// assignedModel/ignoreRateLimit/media flags/disabledKinds/
/// allowPrivateNetworking). A credential or a proxy-pool
/// binding is refused, never stored.
#[allow(clippy::too_many_lines)] // field sequence mirrors Go handler order
pub fn connection_update(raw: &Map<String, Value>, id: &str, body: &str) -> WriteOutcome {
    let id = id.trim();
    if id.is_empty() {
        return error(400, "missing connection id");
    }
    let Some(payload) = parse_object_or_null(body) else {
        return error(400, "invalid JSON");
    };
    if !SYNTHETIC_IDS.contains(&id) {
        return gap(CUSTOM_GAP);
    }
    if let Some(key) = payload.get("apiKey").and_then(Value::as_str)
        && !key.trim().is_empty()
    {
        return error(
            400,
            "apiKey is not supported for the keyless Zen/Kilo free lanes",
        );
    }
    if let Some(pool) = payload.get("proxyPoolId") {
        let bound = match pool {
            Value::String(text) => {
                let text = text.trim();
                !text.is_empty() && text != "__none__"
            }
            _ => false,
        };
        if bound {
            let pid = pool.as_str().map_or("", str::trim);
            let exists = raw
                .get("proxyPools")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_object)
                .any(|p| p.get("id").and_then(Value::as_str) == Some(pid));
            if !exists {
                return error(400, "Proxy pool not found");
            }
        }
    }
    // Expiry registry validation, Go order/messages.
    let expiry_type = payload.get("expiryType").and_then(Value::as_str);
    if let Some(kind) = expiry_type.map(str::trim).filter(|k| !k.is_empty())
        && !matches!(
            kind,
            "oauth_token" | "subscription" | "api_credits" | "free_tier_reset"
        )
    {
        return error(
            400,
            &format!(
                "invalid expiryType {kind} (want oauth_token, subscription, api_credits or free_tier_reset)"
            ),
        );
    }
    let expires_at = payload.get("expiresAt").and_then(Value::as_str);
    if let Some(stamp) = expires_at.map(str::trim).filter(|s| !s.is_empty())
        && parse_rfc3339_ms(stamp).is_none()
    {
        return error(
            400,
            &format!("invalid expiresAt {stamp} (want an RFC3339 timestamp)"),
        );
    }
    // Go truncates to int before the range check.
    #[allow(clippy::cast_possible_truncation)]
    let alert_days = payload
        .get("alertDays")
        .and_then(Value::as_f64)
        .map(|days| days as i64);
    if let Some(days) = alert_days
        && !(0..=365).contains(&days)
    {
        return error(400, "invalid alertDays (want 0..365)");
    }
    let note = payload.get("note").and_then(Value::as_str);
    if let Some(text) = note.map(str::trim)
        && text.len() > 500
    {
        // Go's message carries the constant name verbatim.
        return error(400, "note exceeds max maxConnectionNoteLen");
    }

    let (was_active, _) = connection_flags(raw, id);
    // The vendored UI toggles with numeric 1/0 (list emits
    // isActive as 1/0) while Go's handler parses bool only;
    // accept bool, number and "true"/"1"/"false"/"0" alike
    // (Go parseMediaBool shapes) so the UI toggle lands.
    let is_active = payload
        .get("isActive")
        .and_then(parse_media_bool)
        .unwrap_or(was_active);
    // Go fast path: an isActive-only update answers the
    // short shape (unknown fields ride along).
    let only_active = payload
        .get("isActive")
        .is_some_and(|v| parse_media_bool(v).is_some())
        && [
            "name",
            "priority",
            "data",
            "providerSpecificData",
            "assignedModel",
            "proxyPoolId",
            "allowPrivateNetworking",
            "expiryType",
            "expiresAt",
            "alertDays",
            "note",
        ]
        .iter()
        .all(|field| !payload.contains_key(*field))
        && ["ignoreRateLimit", "mediaEnabled", "isMediaActive"]
            .iter()
            .all(|field| {
                payload
                    .get(*field)
                    .is_none_or(|v| parse_media_bool(v).is_none())
            })
        && !payload.get("disabledKinds").is_some_and(Value::is_array)
        && payload
            .get("apiKey")
            .and_then(Value::as_str)
            .is_none_or(|key| key.trim().is_empty());
    let mut next = raw.clone();
    {
        let state = raw_object_mut(&mut next, "connectionState");
        let entry = state
            .entry(id.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        let entry = entry.as_object_mut().expect("object entry");
        if let Some(active) = payload.get("isActive").and_then(parse_media_bool) {
            entry.insert("isActive".to_string(), json!(active));
        }
        if let Some(name) = payload
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
        {
            entry.insert("name".to_string(), json!(name));
        }
        if let Some(priority) = payload.get("priority").and_then(Value::as_f64) {
            #[allow(clippy::cast_possible_truncation)] // Go int(float64)
            entry.insert("priority".to_string(), json!(priority as i64));
        }
        if let Some(text) = note {
            entry.insert("note".to_string(), json!(text.trim()));
        }
        if let Some(kind) = expiry_type {
            entry.insert("expiryType".to_string(), json!(kind.trim()));
        }
        if let Some(stamp) = expires_at {
            entry.insert("expiresAt".to_string(), json!(stamp.trim()));
        }
        if let Some(days) = alert_days {
            entry.insert("alertDays".to_string(), json!(days));
        }
        // Go stores media flags as given but deletes a false
        // ignoreRateLimit / non-true allowPrivateNetworking.
        for field in ["mediaEnabled", "isMediaActive"] {
            if let Some(flag) = payload.get(field).and_then(parse_media_bool) {
                entry.insert(field.to_string(), json!(flag));
            }
        }
        if let Some(flag) = payload.get("ignoreRateLimit").and_then(parse_media_bool) {
            if flag {
                entry.insert("ignoreRateLimit".to_string(), json!(true));
            } else {
                entry.remove("ignoreRateLimit");
            }
        }
        if payload.contains_key("allowPrivateNetworking") {
            if payload
                .get("allowPrivateNetworking")
                .and_then(parse_media_bool)
                == Some(true)
            {
                entry.insert("allowPrivateNetworking".to_string(), json!(true));
            } else {
                entry.remove("allowPrivateNetworking");
            }
        }
        if let Some(kinds) = payload.get("disabledKinds").and_then(Value::as_array) {
            let kinds: Vec<Value> = kinds
                .iter()
                .filter_map(Value::as_str)
                .map(|k| json!(k))
                .collect();
            entry.insert("disabledKinds".to_string(), Value::Array(kinds));
        }
        match payload.get("assignedModel") {
            Some(Value::String(model)) => {
                entry.insert("assignedModel".to_string(), json!(model));
            }
            Some(Value::Null) => {
                entry.remove("assignedModel");
            }
            _ => {}
        }
        // Safe `data` / `providerSpecificData` fields merge
        // like Go's blob merge; secret keys never land.
        for source in ["data", "providerSpecificData"] {
            // Go also merges a JSON-string `data` blob.
            let parsed_string;
            let blob = match payload.get(source) {
                Some(Value::Object(map)) => Some(map),
                Some(Value::String(text)) if source == "data" => {
                    parsed_string = parse_object(text);
                    parsed_string.as_ref()
                }
                _ => None,
            };
            if let Some(blob) = blob {
                for field in [
                    "displayName",
                    "defaultModel",
                    "testStatus",
                    "lastError",
                    "assignedModel",
                    "ignoreRateLimit",
                    "mediaEnabled",
                    "isMediaActive",
                    "disabledKinds",
                ] {
                    if let Some(value) = blob.get(field) {
                        entry.insert(field.to_string(), value.clone());
                    }
                }
            }
        }
    }
    if only_active {
        return ok(
            json!({ "status": "ok", "id": id, "isActive": is_active }),
            next,
        );
    }
    let media = connection_media_active(&next, id);
    ok(
        json!({
            "status": "ok",
            "id": id,
            "isActive": is_active,
            "mediaEnabled": media,
            "isMediaActive": media,
        }),
        next,
    )
}

/// Stored media flag for one lane (default active; an
/// explicit false or a `media` disabled kind turns it off).
#[must_use]
pub fn connection_media_active(raw: &Map<String, Value>, id: &str) -> bool {
    let Some(state) = connection_state(raw, id) else {
        return true;
    };
    // Go parseMediaBool: bool, number, "false"/"0"/"true"/"1".
    let media_flag = |field: &str| state.get(field).and_then(parse_media_bool);
    if ["mediaEnabled", "isMediaActive"]
        .iter()
        .any(|field| media_flag(field) == Some(false))
    {
        return false;
    }
    !state
        .get("disabledKinds")
        .and_then(Value::as_array)
        .is_some_and(|kinds| kinds.iter().any(|k| k.as_str() == Some("media")))
}

/// `POST /api/connections/{id}/reorder` for the synthetic
/// pair: swap priorities with the neighbour in `direction`
/// (clamped at the ends, Go renumbers 1..N), answer Go's
/// `{status, id, connections}` with the pair's sanitized
/// rows built by the caller (`connections` placeholder here
/// is replaced at the edge; the recording op sees ids).
pub fn connection_reorder(raw: &Map<String, Value>, id: &str, body: &str) -> WriteOutcome {
    let id = id.trim();
    if id.is_empty() {
        return error(400, "missing connection id");
    }
    let Some(payload) = parse_object_or_null(body) else {
        return error(400, "invalid JSON");
    };
    if !typed_string_fields(&payload, &["direction"]) {
        return error(400, "invalid JSON");
    }
    let direction = payload
        .get("direction")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if direction != "up" && direction != "down" {
        return error(400, "direction must be \"up\" or \"down\"");
    }
    if !SYNTHETIC_IDS.contains(&id) {
        return gap(CUSTOM_GAP);
    }
    let mut order: Vec<&str> = SYNTHETIC_IDS.to_vec();
    order.sort_by_key(|lane| connection_flags(raw, lane).1);
    let pos = order.iter().position(|lane| *lane == id).unwrap_or(0);
    let swap_with = if direction == "up" {
        pos.checked_sub(1)
    } else if pos + 1 < order.len() {
        Some(pos + 1)
    } else {
        None
    };
    if let Some(other) = swap_with {
        order.swap(pos, other);
    }
    let mut next = raw.clone();
    {
        let state = raw_object_mut(&mut next, "connectionState");
        for (index, lane) in order.iter().enumerate() {
            let entry = state
                .entry((*lane).to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if !entry.is_object() {
                *entry = Value::Object(Map::new());
            }
            entry
                .as_object_mut()
                .expect("object entry")
                .insert("priority".to_string(), json!(index + 1));
        }
    }
    ok(
        json!({ "status": "ok", "id": id, "connections": order }),
        next,
    )
}

/// Persist a connection probe outcome (`testStatus` /
/// `lastError` / `lastErrorAt`) like Go's probe persistence.
pub fn connection_probe_record(
    raw: &Map<String, Value>,
    id: &str,
    valid: bool,
    message: &str,
    now_ms: i64,
) -> Map<String, Value> {
    let mut next = raw.clone();
    let state = raw_object_mut(&mut next, "connectionState");
    let entry = state
        .entry(id.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    let entry = entry.as_object_mut().expect("object entry");
    entry.insert(
        "testStatus".to_string(),
        json!(if valid { "active" } else { "error" }),
    );
    entry.insert("lastError".to_string(), json!(message));
    entry.insert("lastErrorAt".to_string(), json!(format_rfc3339(now_ms)));
    entry.insert("lastChecked".to_string(), json!(format_rfc3339(now_ms)));
    next
}

// ---------- provider nodes: validate / availability ----------

/// Alias spellings (`ProviderAliasMap` keys), for the
/// availability reason wording only.
const ALIAS_PREFIXES: &[&str] = &[
    "orca",
    "b-ai",
    "agnes-ai",
    "atria-asi",
    "dahl-inference",
    "thh",
    "th",
    "aai",
    "au",
    "ag",
    "agcpy",
    "ocacp",
    "ali",
    "ali-tp",
    "alii",
    "alitp",
    "qc",
    "qctp",
    "qwen-cloud",
    "ant",
    "ark",
    "az",
    "bb",
    "bfl",
    "bpm",
    "brave",
    "br",
    "aws-bedrock",
    "brx",
    "bedrock-grok",
    "cb",
    "cbai",
    "cgt",
    "chatgpt-plan",
    "siwc",
    "wb",
    "work-buddy",
    "tencent-workbuddy",
    "cc",
    "cd",
    "cf",
    "ch",
    "cl",
    "cmc",
    "cmc-go",
    "cmc-goat",
    "cp",
    "cu",
    "cx",
    "dg",
    "ds",
    "ds-web",
    "sp",
    "el",
    "fal",
    "fb",
    "fish",
    "fl",
    "fp",
    "freepi",
    "fw",
    "gb",
    "gc",
    "gweb",
    "gcli",
    "gaip",
    "gh",
    "gl",
    "glmcn",
    "gpse",
    "gq",
    "grok-build",
    "gw",
    "uc",
    "veo-free",
    "hf",
    "hyp",
    "if",
    "jina",
    "kc",
    "ki",
    "km",
    "kr",
    "mimo",
    "mm",
    "mmc",
    "mmg",
    "mmf",
    "nb",
    "muse-ai",
    "meta-model-api",
    "muse-code",
    "muse-subscription",
    "systemone",
    "drex",
    "ne",
    "nous-portal",
    "nous-research",
    "ns",
    "nv",
    "oa",
    "od",
    "oc",
    "ocg",
    "ocz",
    "or",
    "pa",
    "polly",
    "pplx",
    "pplx-agent",
    "pplx-responses",
    "pw",
    "qd",
    "qdcn",
    "qdteam",
    "runway",
    "stability",
    "syn",
    "synthetic-new",
    "tg",
    "vali",
    "vercel",
    "vn",
    "xmtp",
    "af",
    "bzl",
    "dx",
    "oad",
    "bm",
    "cbcn",
    "dv",
    "hunyuan",
    "kgw",
    "ps",
    "qianfan",
    "samba",
    "tr",
    "totu",
    "marscode",
    "voyage",
    "vx",
    "vxp",
    "ws",
    "xq",
    "zd",
    "atmo",
    "rc",
    "hc",
    "dr",
];

fn node_id_literal(node_type: &str, api_type: &str) -> String {
    match node_type {
        "anthropic-compatible" => "anthropic-compatible".to_string(),
        "custom-embedding" => "custom-embedding".to_string(),
        _ => {
            let api = match api_type {
                "responses" | "custom-json" => api_type,
                _ => "chat",
            };
            format!("openai-compatible-{api}")
        }
    }
}

/// `POST /api/provider-nodes/availability`: Go's advisory
/// prefix/suffix check over the reserved set (no nodes exist
/// here, so nothing is taken by a node).
pub fn node_availability(body: &str) -> WriteOutcome {
    let Some(payload) = parse_object(body) else {
        return error(400, "invalid JSON");
    };
    if !typed_string_fields(&payload, &["prefix", "urlSuffix", "type", "apiType"]) {
        return error(400, "invalid JSON");
    }
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let (prefix, suffix) = (text("prefix"), text("urlSuffix"));
    let node_type = {
        let value = text("type");
        if value.is_empty() {
            "openai-compatible".to_string()
        } else {
            value
        }
    };
    let api_type = {
        let value = text("apiType");
        if value.is_empty() {
            "chat".to_string()
        } else {
            value
        }
    };
    let prefix_result = if prefix.is_empty() {
        if node_type == "custom-embedding" {
            json!({
                "value": prefix,
                "status": "invalid",
                "reason": "Prefix is required for custom embedding providers.",
            })
        } else {
            json!({
                "value": prefix,
                "status": "automatic",
                "reason": "A prefix will be assigned automatically when you save.",
            })
        }
    } else if crate::dashboard_api::is_reserved_prefix(&prefix) {
        let lower = prefix.to_ascii_lowercase();
        let reason = if ALIAS_PREFIXES.contains(&lower.as_str()) {
            format!("Already used by provider alias \"{lower}\".")
        } else {
            format!("Already used by provider \"{lower}\".")
        };
        json!({ "value": prefix, "status": "taken", "reason": reason })
    } else {
        json!({ "value": prefix, "status": "available" })
    };
    let suffix_result = if suffix.is_empty() {
        json!({
            "value": suffix,
            "status": "random",
            "reason": "A random URL suffix will be assigned when you save.",
        })
    } else if let Err(reason) = validate_node_suffix(&suffix) {
        json!({ "value": suffix, "status": "invalid", "reason": reason })
    } else {
        let id = format!("{}-{suffix}", node_id_literal(&node_type, &api_type));
        if id.len() > 96 {
            json!({
                "value": suffix,
                "status": "invalid",
                "reason": "The provider id is too long.",
                "providerId": id,
            })
        } else {
            json!({ "value": suffix, "status": "available", "providerId": id })
        }
    };
    ok_no_write(json!({ "prefix": prefix_result, "urlSuffix": suffix_result }))
}

/// Go `validateNodeIDSuffix`.
fn validate_node_suffix(suffix: &str) -> Result<(), String> {
    if suffix.len() > 96 {
        return Err("URL suffix is too long (max 96 characters)".to_string());
    }
    let shape_ok = suffix.len() <= 64
        && suffix
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && suffix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !shape_ok {
        return Err(
            "URL suffix may only contain letters, numbers, dots, hyphens and underscores, and must start with a letter or number"
                .to_string(),
        );
    }
    for literal in [
        "openai-compatible",
        "anthropic-compatible",
        "custom-embedding",
    ] {
        if suffix.to_ascii_lowercase().starts_with(literal) {
            return Err(format!("URL suffix must not start with \"{literal}\""));
        }
    }
    Ok(())
}

/// Parsed provider-node validate request after Go's pure
/// validation; the edge probes `probe_url` only when this
/// returns `Probe`.
pub enum NodeValidate {
    /// Answer this outcome directly (200 `{valid, error}`).
    Done(WriteOutcome),
    /// Probe `GET {base}/models` with the supplied key.
    Probe { base_url: String, api_key: String },
}

/// `POST /api/provider-nodes/validate` pure half: required
/// fields, URL shape, cloud-metadata + private/SSRF guards.
/// Unlike Go there is no loopback-caller bypass (auth is
/// off, so every caller is untrusted) and no chat/embeddings
/// fallback probe — the edge only GETs `{base}/models`.
pub fn node_validate(body: &str) -> NodeValidate {
    let done = |message: &str| {
        NodeValidate::Done(ok_no_write(json!({ "valid": false, "error": message })))
    };
    let payload = if body.trim().is_empty() {
        Map::new()
    } else {
        match parse_object_or_null(body) {
            Some(map) => map,
            None => return NodeValidate::Done(error(400, "invalid JSON")),
        }
    };
    if !typed_string_fields(
        &payload,
        &["baseUrl", "apiKey", "type", "modelId", "apiType"],
    ) {
        return NodeValidate::Done(error(400, "invalid JSON"));
    }
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let (base_url, api_key) = (text("baseUrl"), text("apiKey"));
    if base_url.is_empty() || api_key.is_empty() {
        return done("Base URL and API key required");
    }
    let Some(host) = http_url_host(&base_url) else {
        return done("Invalid URL format");
    };
    if is_cloud_metadata_host(&host) || is_private_host(&host) {
        return done("URL not allowed");
    }
    NodeValidate::Probe { base_url, api_key }
}

/// Host of an absolute http(s) URL, lowercased, brackets
/// stripped; `None` for anything else (Go `isValidHTTPURL`).
#[must_use]
pub fn http_url_host(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    if authority.is_empty() || authority.chars().any(char::is_whitespace) {
        return None;
    }
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next()?
    } else {
        authority.split(':').next()?
    };
    if host.is_empty() {
        return None;
    }
    Some(host.trim_end_matches('.').to_ascii_lowercase())
}

/// Cloud metadata hostnames/addresses (Go
/// `IsCloudMetadataURL` static half; DNS resolution of a
/// public name is the edge client's problem, and the
/// private-host guard below covers literal answers).
#[must_use]
pub fn is_cloud_metadata_host(host: &str) -> bool {
    if host == "metadata.google.internal" || host.ends_with(".metadata.google.internal") {
        return true;
    }
    for suffix in [".nip.io", ".sslip.io"] {
        if let Some(prefix) = host.strip_suffix(suffix) {
            let candidate = prefix.replace('-', ".");
            if let Ok(ip) = candidate.parse::<std::net::IpAddr>()
                && is_metadata_ip(ip)
            {
                return true;
            }
        }
    }
    if let Ok(number) = host.parse::<u32>() {
        return is_metadata_ip(std::net::IpAddr::V4(std::net::Ipv4Addr::from(number)));
    }
    host.parse::<std::net::IpAddr>().is_ok_and(is_metadata_ip)
}

fn is_metadata_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            (o[0] == 169 && o[1] == 254)
                || v4 == std::net::Ipv4Addr::new(100, 100, 100, 200)
                || v4 == std::net::Ipv4Addr::new(192, 0, 0, 192)
        }
        std::net::IpAddr::V6(v6) => {
            let seg = v6.segments();
            (seg[0] & 0xffc0) == 0xfe80
                || v6
                    == "fd00:ec2::254"
                        .parse::<std::net::Ipv6Addr>()
                        .expect("literal")
        }
    }
}

/// Private/reserved literal host or blocked hostname (Go
/// `AssertPublicURL` static half).
#[must_use]
pub fn is_private_host(host: &str) -> bool {
    if matches!(host, "localhost" | "ip6-localhost" | "ip6-loopback")
        || [".internal", ".local", ".localhost"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
    {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => {
            let o = v4.octets();
            o[0] == 0
                || o[0] == 10
                || o[0] == 127
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 169 && o[1] == 254)
                || (o[0] == 172 && (o[1] & 0xf0) == 16)
                || (o[0] == 192 && o[1] == 168)
                || v4.is_multicast()
                || v4.is_broadcast()
        }
        Ok(std::net::IpAddr::V6(v6)) => {
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return true;
            }
            let seg = v6.segments();
            if (seg[0] & 0xffc0) == 0xfe80 || (seg[0] & 0xfe00) == 0xfc00 {
                return true;
            }
            // IPv4-mapped / NAT64 / compatible tails recurse.
            if seg[..5] == [0, 0, 0, 0, 0] && (seg[5] == 0xffff || seg[5] == 0) {
                let tail = std::net::Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    u8::try_from(seg[6] & 0xff).unwrap_or(0),
                    (seg[7] >> 8) as u8,
                    u8::try_from(seg[7] & 0xff).unwrap_or(0),
                );
                return is_private_host(&tail.to_string());
            }
            if seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2..6] == [0, 0, 0, 0] {
                let tail = std::net::Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    u8::try_from(seg[6] & 0xff).unwrap_or(0),
                    (seg[7] >> 8) as u8,
                    u8::try_from(seg[7] & 0xff).unwrap_or(0),
                );
                return is_private_host(&tail.to_string());
            }
            false
        }
        Err(_) => false,
    }
}

/// Verdict for a `{base}/models` probe status (Go messages).
#[must_use]
pub fn node_validate_verdict(status: u16) -> Value {
    match status {
        200 => json!({ "valid": true }),
        401 | 403 => json!({ "valid": false, "error": "API key unauthorized" }),
        404 => json!({
            "valid": false,
            "error": "/models endpoint not found - try chat validation with model ID",
        }),
        500..=599 => json!({ "valid": false, "error": "Server error - try again later" }),
        other => json!({ "valid": false, "error": format!("Unexpected response ({other})") }),
    }
}

// ---------- provider header overrides ----------

/// Headers an override may never carry (Go
/// `blockedOverrideHeaderNames`, wire order).
pub const BLOCKED_HEADERS: [&str; 14] = [
    "authorization",
    "connection",
    "content-length",
    "content-type",
    "cookie",
    "host",
    "transfer-encoding",
    // 1b-0: secret-carrying headers an override must never
    // smuggle past the vault/denylist (Go list + hardening).
    "x-api-key",
    "api-key",
    "x-goog-api-key",
    "proxy-authorization",
    "x-auth-token",
    "x-access-token",
    "set-cookie",
];

/// Stored override headers for one provider (canonical key
/// only, like Go's `providerOverrideFromRaw`).
#[must_use]
pub fn override_headers(raw: &Map<String, Value>, provider: &str) -> Map<String, Value> {
    let canonical = canonical_provider(provider);
    let stored = raw
        .get("providerOverrides")
        .and_then(Value::as_object)
        .and_then(|all| all.get(&canonical))
        .and_then(Value::as_object);
    // Pre-existing blocked headers (planted before the
    // 1b-0 blocklist, e.g. x-api-key) never surface or
    // apply upstream.
    stored.map_or_else(Map::new, |entry| {
        entry
            .get("headers")
            .and_then(Value::as_object)
            .map_or_else(Map::new, |headers| {
                headers
                    .iter()
                    .filter(|(name, _)| {
                        !BLOCKED_HEADERS.contains(&name.to_ascii_lowercase().as_str())
                    })
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect()
            })
    })
}

/// Drop blocked override headers from every stored
/// provider entry (persist path: a pre-existing x-api-key
/// override must not survive the next save).
pub fn strip_blocked_overrides(raw: &mut Map<String, Value>) {
    let Some(all) = raw
        .get_mut("providerOverrides")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    for entry in all.values_mut() {
        if let Some(headers) = entry
            .as_object_mut()
            .and_then(|entry| entry.get_mut("headers"))
            .and_then(Value::as_object_mut)
        {
            headers
                .retain(|name, _| !BLOCKED_HEADERS.contains(&name.to_ascii_lowercase().as_str()));
        }
    }
}

/// `GET /api/providers/{id}/overrides`. Builtin headers are
/// empty for both lanes (Go registry carries no static
/// headers for opencode/kilocode; the Kilo authorization
/// header is a credential and never echoed).
pub fn overrides_get(raw: &Map<String, Value>, provider: &str) -> WriteOutcome {
    let provider = unescape_segment(provider);
    if provider.is_empty() {
        return error(400, "missing provider id");
    }
    let canonical = canonical_provider(&provider);
    ok_no_write(json!({
        "provider": canonical,
        "headers": override_headers(raw, &provider),
        "builtinHeaders": {},
        "blockedHeaders": BLOCKED_HEADERS,
    }))
}

fn canonical_header_name(name: &str) -> String {
    // Go http.CanonicalHeaderKey: title-case each dash part,
    // unless the name carries non-token bytes (rejected here
    // before this runs).
    name.split('-')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    first.to_ascii_uppercase().to_string() + &chars.as_str().to_ascii_lowercase()
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// Go `db.NormalizeProviderOverrides`: ≤20 headers, RFC 7230
/// token names, blocked names, value byte rules, ≤8192
/// bytes, case-variant conflicts. Empty clears.
fn normalize_overrides(headers: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    if headers.len() > 20 {
        return Err("too many headers (max 20)".to_string());
    }
    let mut clean = Map::new();
    let mut seen: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    // Sorted iteration: Go map order is random, but the
    // first reported error should be deterministic here.
    let mut names: Vec<&String> = headers.keys().collect();
    names.sort();
    for name in names {
        let Some(value) = headers[name].as_str() else {
            return Err("invalid JSON".to_string());
        };
        if name.is_empty() {
            return Err("header name cannot be empty".to_string());
        }
        let token = name.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    '!' | '#'
                        | '$'
                        | '%'
                        | '&'
                        | '\''
                        | '*'
                        | '+'
                        | '-'
                        | '.'
                        | '^'
                        | '_'
                        | '`'
                        | '|'
                        | '~'
                )
        });
        if !token {
            return Err(format!("invalid header name: {name}"));
        }
        if BLOCKED_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            return Err(format!("header {name} cannot be overridden"));
        }
        for byte in value.bytes() {
            if byte == 0 || byte == 0x7f || byte == b'\r' || byte == b'\n' {
                return Err(format!("header {name} forbidden char"));
            }
            if byte < 0x20 && byte != 0x09 {
                return Err(format!("header {name} invalid byte 0x{byte:02x}"));
            }
        }
        if value.len() > 8192 {
            return Err(format!("header {name} value too long (max 8192)"));
        }
        let lower = name.to_ascii_lowercase();
        if let Some(previous) = seen.get(&lower)
            && previous != value
        {
            return Err(format!("conflicting case-variant headers for {name}"));
        }
        seen.insert(lower, value.to_string());
        clean.insert(canonical_header_name(name), json!(value));
    }
    Ok(clean)
}

/// `PUT /api/providers/{id}/overrides` `{headers}`; an empty
/// payload clears the stored override.
pub fn overrides_put(raw: &Map<String, Value>, provider: &str, body: &str) -> WriteOutcome {
    let provider = unescape_segment(provider);
    if provider.is_empty() {
        return error(400, "missing provider id");
    }
    let canonical = canonical_provider(&provider);
    let Some(payload) = parse_object_or_null(body) else {
        return error(400, "invalid JSON");
    };
    let headers = match payload.get("headers") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return error(400, "invalid JSON"),
    };
    let clean = match normalize_overrides(&headers) {
        Ok(clean) => clean,
        Err(message) => return error(400, &message),
    };
    let mut next = raw.clone();
    {
        // Go writes only the headers key: neighbour fields
        // (seatBudgetMs, retryPolicy, ...) survive a save/clear.
        let all = raw_object_mut(&mut next, "providerOverrides");
        let entry = all
            .entry(canonical.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        let entry = entry.as_object_mut().expect("object entry");
        if clean.is_empty() {
            entry.remove("headers");
        } else {
            entry.insert("headers".to_string(), Value::Object(clean.clone()));
        }
        if entry.is_empty() {
            all.remove(&canonical);
        }
        if all.is_empty() {
            next.remove("providerOverrides");
        }
    }
    ok(json!({ "provider": canonical, "headers": clean }), next)
}

// ---------- per-model caps overrides ----------

/// Editable caps fields (Go `CapsOverrideFields`).
#[must_use]
pub fn caps_fields() -> Value {
    let field = |key: &str, label: &str, desc: &str, kind: &str| json!({ "key": key, "label": label, "desc": desc, "type": kind });
    json!([
        field("vision", "Vision", "Reads image input", "boolean"),
        field("pdf", "PDF", "Reads PDF / documents", "boolean"),
        field("audioInput", "Audio input", "Reads audio input", "boolean"),
        field("videoInput", "Video input", "Reads video input", "boolean"),
        field("imageOutput", "Image output", "Generates images", "boolean"),
        field("audioOutput", "Audio output", "Generates audio", "boolean"),
        field(
            "search",
            "Web search",
            "Built-in web search / grounding",
            "boolean"
        ),
        field(
            "tools",
            "Tool calling",
            "Function / tool calling",
            "boolean"
        ),
        field("reasoning", "Reasoning", "Thinking / reasoning", "boolean"),
        field(
            "forcedToolChoice",
            "Forced tool choice",
            "Accepts forced/hosted tool_choice pins",
            "boolean",
        ),
        field(
            "contextWindow",
            "Context window",
            "Max input tokens",
            "number"
        ),
        field("maxOutput", "Max output", "Max output tokens", "number"),
    ])
}

const CAPS_BOOL_FIELDS: [&str; 10] = [
    "vision",
    "pdf",
    "audioInput",
    "videoInput",
    "imageOutput",
    "audioOutput",
    "search",
    "tools",
    "reasoning",
    "forcedToolChoice",
];
const CAPS_NUM_FIELDS: [&str; 2] = ["contextWindow", "maxOutput"];
/// Go `ModelCapsOverrideMaxTokens`.
pub const CAPS_MAX_TOKENS: i64 = 10_000_000;

/// Go `NormalizeModelCapsOverride`: unknown keys dropped,
/// booleans must be real booleans, numbers (or numeric
/// strings) integers in 1..=10^7, null = Auto (dropped).
#[must_use]
pub fn normalize_caps_override(input: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for field in CAPS_BOOL_FIELDS {
        if let Some(flag) = input.get(field).and_then(Value::as_bool) {
            out.insert(field.to_string(), json!(flag));
        }
    }
    for field in CAPS_NUM_FIELDS {
        let number = match input.get(field) {
            Some(Value::Number(n)) => n.as_f64(),
            Some(Value::String(text)) => parse_go_float(text.trim()),
            _ => None,
        };
        if let Some(value) = number
            && value.is_finite()
            && value.fract() == 0.0
            && (1.0..=10_000_000.0).contains(&value)
        {
            #[allow(clippy::cast_possible_truncation)]
            out.insert(field.to_string(), json!(value as i64));
        }
    }
    out
}

/// Go `strconv.ParseFloat`: decimal, hex float (`0x1p4`), and
/// Go-literal underscores.
fn parse_go_float(text: &str) -> Option<f64> {
    let cleaned: String = text.chars().filter(|c| *c != '_').collect();
    if let Ok(value) = cleaned.parse::<f64>() {
        return Some(value);
    }
    let (sign, rest) = match cleaned.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, cleaned.strip_prefix('+').unwrap_or(&cleaned)),
    };
    let hex = rest
        .strip_prefix("0x")
        .or_else(|| rest.strip_prefix("0X"))?;
    let (mantissa, exponent) = hex.split_once(['p', 'P'])?;
    let exponent: i32 = exponent.parse().ok()?;
    let (whole, fraction) = match mantissa.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (mantissa, ""),
    };
    let mut value = 0.0_f64;
    for digit in whole.chars() {
        value = value * 16.0 + f64::from(digit.to_digit(16)?);
    }
    let mut place = 1.0 / 16.0;
    for digit in fraction.chars() {
        value += f64::from(digit.to_digit(16)?) * place;
        place /= 16.0;
    }
    Some(sign * value * 2.0_f64.powi(exponent))
}

/// Stored sparse caps override for one provider+model.
#[must_use]
pub fn caps_override(raw: &Map<String, Value>, provider: &str, model: &str) -> Map<String, Value> {
    let canonical = canonical_provider(provider);
    raw.get("modelCapsOverrides")
        .and_then(Value::as_object)
        .and_then(|all| all.get(&canonical))
        .and_then(Value::as_object)
        .and_then(|models| models.get(model))
        .and_then(Value::as_object)
        // Go returns the stored row verbatim on read; only
        // writes normalize.
        .cloned()
        .unwrap_or_default()
}

/// Detected caps block (Go `CapabilitiesDetail` shape) from
/// a catalog row when one resolved, else the floor values.
#[must_use]
pub fn detected_caps(model: Option<&router_providers::zen_catalog::ModelDef>) -> Value {
    let vision = model.is_some_and(|m| m.input.iter().any(|kind| kind == "image"));
    let reasoning = model.is_some_and(|m| m.reasoning);
    let tools = model.and_then(|m| m.supports_tools).unwrap_or(true);
    let context = model.map_or(0, |m| m.context_window);
    let max_output = model.map_or(0, |m| m.max_tokens);
    json!({
        "vision": vision,
        "pdf": false,
        "audioInput": false,
        "videoInput": false,
        "imageOutput": false,
        "audioOutput": false,
        "search": false,
        "tools": tools,
        "reasoning": reasoning,
        "jailbreak": false,
        "thinkingFormat": null,
        "thinkingCanDisable": false,
        "thinkingRange": null,
        "thinkingEffortSupported": reasoning,
        "contextWindow": if context > 0 { context } else { 128_000 },
        "maxOutput": if max_output > 0 { max_output } else { 4_096 },
    })
}

/// `GET /api/providers/{id}/models/{model}/caps`.
#[allow(clippy::needless_pass_by_value)] // detected moved into body
pub fn caps_get(
    raw: &Map<String, Value>,
    provider: &str,
    model: &str,
    detected: Value,
) -> WriteOutcome {
    let provider = unescape_segment(provider);
    let model = unescape_segment(model);
    if provider.is_empty() || model.is_empty() {
        return error(400, "missing provider id or model");
    }
    let canonical = canonical_provider(&provider);
    ok_no_write(json!({
        "provider": canonical,
        "model": model,
        "capsOverride": caps_override(raw, &provider, &model),
        "detected": detected,
        "fields": caps_fields(),
        "maxTokens": CAPS_MAX_TOKENS,
    }))
}

/// `PUT /api/providers/{id}/models/{model}/caps`
/// `{capsOverride}`; empty clears the row.
#[allow(clippy::needless_pass_by_value)] // detected moved into body
pub fn caps_put(
    raw: &Map<String, Value>,
    provider: &str,
    model: &str,
    body: &str,
    detected: Value,
) -> WriteOutcome {
    let provider = unescape_segment(provider);
    let model = unescape_segment(model);
    if provider.is_empty() || model.is_empty() {
        return error(400, "missing provider id or model");
    }
    let canonical = canonical_provider(&provider);
    let Some(payload) = parse_object_or_null(body) else {
        return error(400, "invalid JSON");
    };
    let input = match payload.get("capsOverride") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return error(400, "invalid JSON"),
    };
    let clean = normalize_caps_override(&input);
    let mut next = raw.clone();
    {
        let all = raw_object_mut(&mut next, "modelCapsOverrides");
        let models = all
            .entry(canonical.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        if !models.is_object() {
            *models = Value::Object(Map::new());
        }
        let models = models.as_object_mut().expect("object entry");
        if clean.is_empty() {
            models.remove(&model);
        } else {
            models.insert(model.clone(), Value::Object(clean.clone()));
        }
        if models.is_empty() {
            all.remove(&canonical);
        }
        if all.is_empty() {
            next.remove("modelCapsOverrides");
        }
    }
    ok(
        json!({
            "provider": canonical,
            "model": model,
            "capsOverride": clean,
            "detected": detected,
        }),
        next,
    )
}

// ---------- notifications ----------

const NOTIFICATION_KINDS: [&str; 4] = ["quota", "failed-request", "security", "job"];

fn notification_events(raw: &Map<String, Value>) -> Vec<Value> {
    raw.get("notifications")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// `GET /api/notifications[?unread=1]`: newest first, cap
/// 100, `{events, unread}` (empty default unchanged).
#[must_use]
pub fn notifications_view(raw: &Map<String, Value>, unread_only: bool) -> Value {
    let mut events = notification_events(raw);
    let unread = events
        .iter()
        .filter(|event| event.get("read").and_then(Value::as_bool) != Some(true))
        .count();
    events.sort_by(|a, b| {
        let key = |event: &Value| {
            (
                event
                    .get("createdAt")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                event.get("id").and_then(Value::as_i64).unwrap_or_default(),
            )
        };
        key(b).cmp(&key(a))
    });
    if unread_only {
        events.retain(|event| event.get("read").and_then(Value::as_bool) != Some(true));
    }
    events.truncate(100);
    json!({ "events": events, "unread": unread })
}

/// `POST /api/notifications`: read / read-all /
/// clear-subject / event intake, Go shapes and errors.
/// `now_ms` stamps intake events.
#[allow(clippy::too_many_lines)] // one handler, Go action switch
pub fn notifications_action(raw: &Map<String, Value>, body: &str, now_ms: i64) -> WriteOutcome {
    let invalid = || WriteOutcome {
        status: 400,
        body: json!({ "error": "invalid JSON" }),
        raw: None,
    };
    let Some(payload) = parse_object_or_null(body) else {
        return invalid();
    };
    if !typed_string_fields(
        &payload,
        &["action", "kind", "subject", "level", "title", "detail"],
    ) || matches!(payload.get("id"), Some(value) if !value.is_null() && value.as_i64().is_none())
    {
        return invalid();
    }
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let flat = |status: u16, body: Value, raw: Option<Map<String, Value>>| WriteOutcome {
        status,
        body,
        raw,
    };
    let mut events = notification_events(raw);
    let store = |events: Vec<Value>| {
        let mut next = raw.clone();
        next.insert("notifications".to_string(), Value::Array(events));
        next
    };
    match text("action").as_str() {
        "read" => {
            let Some(id) = payload.get("id").and_then(Value::as_i64) else {
                return flat(400, json!({ "error": "id is required" }), None);
            };
            let mut found = false;
            for event in &mut events {
                if event.get("id").and_then(Value::as_i64) == Some(id) {
                    found = true;
                    if let Some(object) = event.as_object_mut() {
                        object.insert("read".to_string(), json!(true));
                    }
                }
            }
            if !found {
                return flat(404, json!({ "error": "Notification not found" }), None);
            }
            flat(200, json!({ "ok": true }), Some(store(events)))
        }
        "read-all" => {
            let mut cleared = 0;
            for event in &mut events {
                if event.get("read").and_then(Value::as_bool) != Some(true) {
                    cleared += 1;
                    if let Some(object) = event.as_object_mut() {
                        object.insert("read".to_string(), json!(true));
                    }
                }
            }
            flat(
                200,
                json!({ "ok": true, "cleared": cleared }),
                Some(store(events)),
            )
        }
        "clear-subject" => {
            let (kind, subject) = (text("kind"), text("subject"));
            if kind.is_empty() || subject.is_empty() {
                return flat(
                    400,
                    json!({ "error": "kind and subject are required" }),
                    None,
                );
            }
            let mut cleared = 0;
            for event in &mut events {
                // Go COALESCE(subject, ''): a null subject is "".
                let matches = event.get("kind").and_then(Value::as_str) == Some(kind.as_str())
                    && event
                        .get("subject")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        == subject.as_str()
                    && event.get("read").and_then(Value::as_bool) != Some(true);
                if matches {
                    cleared += 1;
                    if let Some(object) = event.as_object_mut() {
                        object.insert("read".to_string(), json!(true));
                    }
                }
            }
            flat(
                200,
                json!({ "ok": true, "cleared": cleared }),
                Some(store(events)),
            )
        }
        "event" => {
            let (kind, title) = (text("kind"), text("title"));
            if !NOTIFICATION_KINDS.contains(&kind.as_str()) || title.is_empty() {
                return flat(400, json!({ "error": "Unknown action" }), None);
            }
            let level = {
                let level = text("level");
                if level.is_empty() {
                    "info".to_string()
                } else {
                    level
                }
            };
            let subject = text("subject");
            // Dedupe on kind+subject+level while unread (Go).
            if let Some(existing) = events.iter().find(|event| {
                event.get("kind").and_then(Value::as_str) == Some(kind.as_str())
                    && event
                        .get("subject")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        == subject.as_str()
                    && event.get("level").and_then(Value::as_str) == Some(level.as_str())
                    && event.get("read").and_then(Value::as_bool) != Some(true)
            }) {
                let id = existing
                    .get("id")
                    .and_then(Value::as_i64)
                    .unwrap_or_default();
                return flat(200, json!({ "ok": true, "id": id }), None);
            }
            let id = events
                .iter()
                .filter_map(|event| event.get("id").and_then(Value::as_i64))
                .max()
                .unwrap_or_default()
                + 1;
            let detail = text("detail");
            events.push(json!({
                "id": id,
                "kind": kind,
                "level": level,
                "subject": subject,
                "title": title.chars().take(200).collect::<String>(),
                "detail": if detail.is_empty() { Value::Null } else { json!(detail) },
                "createdAt": format_rfc3339(now_ms),
                "read": false,
            }));
            flat(200, json!({ "ok": true, "id": id }), Some(store(events)))
        }
        _ => flat(400, json!({ "error": "Unknown action" }), None),
    }
}

// ---------- proxy pools / jailbreak catalog / tunnel ----------

/// `GET /api/proxy-pools[?includeUsage=true]`: empty shape.
#[must_use]
pub fn proxy_pools_view() -> Value {
    crate::proxy::proxy_pools_view(&Map::new())
}

/// `GET /api/jailbreak/models/catalog`: sorted routable ids
/// (`{models: [...]}`), no jailbreak features behind it.
#[must_use]
pub fn jailbreak_catalog_view(mut ids: Vec<String>) -> Value {
    ids.retain(|id| !id.is_empty());
    ids.sort();
    ids.dedup();
    json!({ "models": ids })
}

/// `GET /api/tunnel/status`: disabled shape, no stored
/// tunnel credentials echoed (auth is off).
#[must_use]
pub fn tunnel_status_view() -> Value {
    json!({
        "tunnel": {
            "enabled": false,
            "settingsEnabled": false,
            "tunnelUrl": "",
            "shortId": "",
            "publicUrl": "",
            "running": false,
            "mode": "quick",
            "customDomain": "",
            "workerUrl": "",
            "previousUrl": "",
            "rotatedAt": "0001-01-01T00:00:00Z",
            "state": "off",
            "reconnecting": false,
            "token": "",
            "cfApiToken": "",
        },
        "tailscale": {
            "enabled": false,
            "settingsEnabled": false,
            "tunnelUrl": "",
            "running": false,
            "loggedIn": false,
            "authKey": "",
        },
        "download": { "downloading": false, "progress": 0 },
    })
}

/// `GET /api/tunnel/tailscale-check`: not-installed shape.
#[must_use]
pub fn tailscale_check_view(os: &str) -> Value {
    json!({
        "installed": false,
        "loggedIn": false,
        "platform": match os {
            "macos" => "darwin",
            other => other,
        },
        "brewAvailable": false,
        "daemonRunning": false,
    })
}

// ---------- model test validation ----------

/// Probe kinds Go knows; only `""`/`llm` run here.
pub const PROBE_KINDS: [&str; 7] = ["", "llm", "embedding", "image", "tts", "stt", "video"];
// (systemone is appended below to keep the list readable)

/// `POST /api/models/test` pure validation: returns the
/// model to probe, or the flat `{ok:false,error}` outcome.
/// Media kinds are a named gap in Go's verdict shape.
#[allow(clippy::result_large_err)] // WriteOutcome is the error shape
pub fn model_test_validate(body: &str) -> Result<String, WriteOutcome> {
    let flat = |status: u16, message: String| WriteOutcome {
        status,
        // Go testModelResult zero fields ride along (json/v2).
        body: json!({
            "ok": false, "latencyMs": 0, "status": 0,
            "error": message, "blocked": false,
        }),
        raw: None,
    };
    let Some(payload) = parse_object(body) else {
        return Err(flat(400, "Model required".to_string()));
    };
    let untrimmed = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let model = untrimmed.trim().to_string();
    // Go checks the untrimmed model; whitespace-only reaches
    // the probe as "".
    if untrimmed.is_empty() {
        return Err(flat(400, "Model required".to_string()));
    }
    if matches!(payload.get("kind"), Some(value) if !value.is_null() && !value.is_string()) {
        return Err(flat(400, "Model required".to_string()));
    }
    let kind = payload
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind == "systemone" || PROBE_KINDS[2..].contains(&kind) {
        return Err(flat(
            200,
            format!("model kind \"{kind}\" is not in the Zen/Kilo-free scope of this router"),
        ));
    }
    if !kind.is_empty() && kind != "llm" {
        return Err(flat(400, format!("unsupported model kind: {kind}")));
    }
    Ok(model)
}

/// Strip a lane prefix (`oc/`, `opencode/`, `kc/`,
/// `kilocode/`) for catalog resolution; bare ids and
/// `combo/<name>` pass through.
#[must_use]
pub fn strip_lane_prefix(model: &str) -> &str {
    for prefix in ["oc/", "opencode/", "kc/", "kilocode/"] {
        if let Some(rest) = model.strip_prefix(prefix) {
            return rest;
        }
    }
    model
}

/// `POST /api/combos/{id}/test-models` pure half: resolve
/// the model list (draft body wins, else the persisted
/// combo by name) and kind. Errors are Go's envelope.
#[allow(clippy::result_large_err)] // WriteOutcome is the error shape
pub fn combo_test_models(
    raw: &Map<String, Value>,
    id: &str,
    body: &str,
) -> Result<Vec<String>, WriteOutcome> {
    let payload = if body.trim().is_empty() {
        Map::new()
    } else {
        parse_object(body).unwrap_or_default()
    };
    let draft_present = payload
        .get("models")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty());
    let mut models: Vec<String> =
        payload
            .get("models")
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|m| m.trim().to_string())
                    .filter(|m| !m.is_empty())
                    .collect()
            });
    if models.is_empty() && draft_present {
        // Go probes the blank-filtered list: zero results, 200.
        return Ok(models);
    }
    if models.is_empty() && !id.is_empty() && id != "draft" {
        let combo = raw
            .get("combos")
            .and_then(Value::as_array)
            .and_then(|rows| {
                rows.iter()
                    .filter_map(Value::as_object)
                    .find(|row| row.get("name").and_then(Value::as_str) == Some(id))
            });
        let Some(combo) = combo else {
            return Err(error(404, "Combo not found"));
        };
        let stored = combo.get("models").and_then(Value::as_array);
        if stored.is_some_and(|items| !items.is_empty()) {
            models = stored.map_or_else(Vec::new, |items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|m| m.trim().to_string())
                    .filter(|m| !m.is_empty())
                    .collect()
            });
            return Ok(models);
        }
    }
    if models.is_empty() {
        return Err(error(400, "No models in combo to test"));
    }
    Ok(models)
}

// ---------- catalog sync ----------

/// Which lanes a `?provider=` sync/refresh targets.
/// `None` = unknown provider (Go-shaped error at the edge).
#[must_use]
pub fn sync_lanes(provider: &str) -> Option<Vec<&'static str>> {
    match provider.trim() {
        "" => Some(vec!["opencode", "kilocode"]),
        "opencode" | "oc" | "zen" => Some(vec!["opencode"]),
        "kilocode" | "kc" | "kilo" => Some(vec!["kilocode"]),
        _ => None,
    }
}

/// Clear deprecation records for models a lane still lists;
/// returns `(new raw, revived count)`. Records are keyed
/// `"<provider>/<model>"` with `{provider, model}` rows
/// (the deprecations read shape).
#[must_use]
pub fn clear_live_deprecations(
    raw: &Map<String, Value>,
    lane: &str,
    live_ids: &[String],
) -> (Option<Map<String, Value>>, usize) {
    let Some(rows) = raw.get("modelDeprecations").and_then(Value::as_object) else {
        return (None, 0);
    };
    let spellings: &[&str] = if lane == "opencode" {
        &["opencode", "oc", "zen"]
    } else {
        &["kilocode", "kc", "kilo"]
    };
    let mut kept = Map::new();
    let mut revived = 0;
    for (key, row) in rows {
        let provider = row
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let model = row.get("model").and_then(Value::as_str).unwrap_or_default();
        let live = spellings.contains(&provider)
            && live_ids
                .iter()
                .any(|id| id == model || strip_lane_prefix(id) == strip_lane_prefix(model));
        if live {
            revived += 1;
        } else {
            kept.insert(key.clone(), row.clone());
        }
    }
    if revived == 0 {
        return (None, 0);
    }
    let mut next = raw.clone();
    if kept.is_empty() {
        next.remove("modelDeprecations");
    } else {
        next.insert("modelDeprecations".to_string(), Value::Object(kept));
    }
    (Some(next), revived)
}

// ---------- currency ----------

/// Public rate providers, Go order (allowlist).
pub const CURRENCY_SOURCES: [&str; 2] = [
    "https://open.er-api.com/v6/latest/USD",
    "https://api.frankfurter.app/latest?from=USD",
];

fn currency_code(value: Option<&Value>) -> Option<String> {
    let text = value.and_then(Value::as_str)?;
    let code = text.trim().to_ascii_uppercase();
    (code.len() == 3 && code.chars().all(|c| c.is_ascii_alphabetic())).then_some(code)
}

fn currency_rate(value: &Value) -> Option<f64> {
    let rate = value.as_f64()?;
    (rate.is_finite() && rate > 0.0 && rate <= 1e9).then_some(rate)
}

/// Normalized stored rate table (≤24 codes, sorted).
fn normalize_rates(value: Option<&Value>) -> Map<String, Value> {
    let mut valid: std::collections::BTreeMap<String, f64> = std::collections::BTreeMap::new();
    if let Some(table) = value.and_then(Value::as_object) {
        for (key, candidate) in table {
            if let Some(code) = currency_code(Some(&json!(key)))
                && let Some(rate) = currency_rate(candidate)
            {
                valid.entry(code).or_insert(rate);
            }
        }
    }
    valid
        .into_iter()
        .take(24)
        .map(|(code, rate)| (code, json!(rate)))
        .collect()
}

/// `POST /api/settings/currency/refresh` pure validation:
/// `(code, codes, showBoth)`. Errors are Go's flat
/// `{error}` shape.
#[allow(clippy::result_large_err)] // WriteOutcome is the error shape
pub fn currency_refresh_validate(
    body: &str,
) -> Result<(String, Vec<String>, Option<bool>), WriteOutcome> {
    let flat = |message: &str| WriteOutcome {
        status: 400,
        body: json!({ "error": message }),
        raw: None,
    };
    let Some(payload) = parse_object_or_null(body) else {
        return Err(flat("invalid JSON"));
    };
    if !typed_string_fields(&payload, &["code"])
        || matches!(payload.get("showBoth"), Some(value) if !value.is_null() && !value.is_boolean())
        || matches!(payload.get("codes"), Some(value) if !value.is_null() && !value.is_array())
        || payload
            .get("codes")
            .and_then(Value::as_array)
            .is_some_and(|items| items.iter().any(|item| !item.is_string()))
    {
        return Err(flat("invalid JSON"));
    }
    let Some(code) = currency_code(payload.get("code")) else {
        return Err(flat("code must be a three-letter currency code"));
    };
    let mut codes: Vec<String> = Vec::new();
    if let Some(requested) = payload.get("codes").and_then(Value::as_array) {
        for candidate in requested {
            if codes.len() == 24 {
                break;
            }
            if let Some(code) = currency_code(Some(candidate))
                && !codes.contains(&code)
            {
                codes.push(code);
            }
        }
    }
    if codes.is_empty() {
        return Err(flat(
            "codes must list at least one three-letter currency code",
        ));
    }
    let show_both = payload.get("showBoth").and_then(Value::as_bool);
    Ok((code, codes, show_both))
}

/// Overlay fetched rates on the stored table (manual rates
/// survive), persist `displayCurrency`, answer Go's shape.
pub fn currency_refresh_apply(
    raw: &Map<String, Value>,
    code: &str,
    codes: &[String],
    show_both: Option<bool>,
    fetched: &Map<String, Value>,
    source: &str,
    now_ms: i64,
) -> WriteOutcome {
    let stored = raw.get("displayCurrency").and_then(Value::as_object);
    let mut merged = normalize_rates(stored.and_then(|s| s.get("rates")));
    let mut fetched_codes: Vec<String> = fetched.keys().cloned().collect();
    fetched_codes.sort();
    for fetched_code in &fetched_codes {
        let Some(normalized) = currency_code(Some(&json!(fetched_code))) else {
            continue;
        };
        let Some(rate) = currency_rate(&fetched[fetched_code]) else {
            continue;
        };
        if !merged.contains_key(&normalized) && merged.len() >= 24 {
            continue;
        }
        merged.insert(normalized, json!(rate));
    }
    let merged = normalize_rates(Some(&Value::Object(merged)));
    let missing: Vec<String> = codes
        .iter()
        .filter(|code| !fetched.contains_key(code.as_str()))
        .cloned()
        .collect();
    let rates_stored = fetched
        .keys()
        .filter(|code| merged.contains_key(code.as_str()))
        .count();
    let show_both = show_both.unwrap_or_else(|| {
        stored
            .and_then(|s| s.get("showBoth"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    });
    let display = json!({
        "code": code,
        "rates": merged,
        "showBoth": show_both,
        "updatedAt": format_rfc3339(now_ms),
    });
    let mut next = raw.clone();
    next.insert("displayCurrency".to_string(), display.clone());
    ok(
        json!({
            "displayCurrency": display,
            "source": source,
            "ratesStored": rates_stored,
            "ratesMissing": missing,
        }),
        next,
    )
}

// ---------- database export / import ----------

/// Secret keys never export: the unified 1b-0 denylist
/// (settings view + export + import share it; sealed
/// ciphertext strips too).
use crate::dashboard_api::SECRET_KEYS as EXPORT_SECRET_KEYS;
/// Sections carried as their own export keys.
const EXPORT_SECTIONS: [&str; 8] = [
    "combos",
    "comboStrategies",
    "comboMeta",
    "modelAliases",
    "customModels",
    "disabledModels",
    "modelCapsOverrides",
    "providerOverrides",
];

/// 1b-0 import/export sanitizer for free-form sections
/// (`connectionState`, `customModels`): recursively drop
/// secret-shaped fields so a backup cannot smuggle
/// credentials (or sealed material) into raw config, and an
/// export never carries them out.
fn sanitize_secret_fields(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| {
                    let lower = key.to_ascii_lowercase();
                    !EXPORT_SECRET_KEYS.contains(&key.as_str())
                        && ![
                            "apikey",
                            "api_key",
                            "secret",
                            "token",
                            "password",
                            "cookie",
                            "authorization",
                            "credential",
                            "wrappeddek",
                            "ciphertext",
                            "privatekey",
                        ]
                        .iter()
                        .any(|needle| lower.contains(needle))
                })
                .map(|(key, value)| (key.clone(), sanitize_secret_fields(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(sanitize_secret_fields).collect()),
        other => other.clone(),
    }
}

/// `GET /api/settings/database` backup payload: settings
/// (secrets stripped), combos + strategies/meta, aliases,
/// custom models, disabled, caps/provider overrides,
/// connection state, notifications. No key material: the
/// keys/proxy-pools/connections sections Go exports do not
/// exist here and are never synthesized.
#[must_use]
pub fn database_export(raw: &Map<String, Value>) -> Value {
    let mut settings = Map::new();
    for (key, value) in raw {
        if EXPORT_SECRET_KEYS.contains(&key.as_str())
            || EXPORT_SECTIONS.contains(&key.as_str())
            || key == "connectionState"
            || key == "notifications"
        {
            continue;
        }
        settings.insert(
            key.clone(),
            crate::dashboard_api::sanitize_secret_value(value),
        );
    }
    let section = |key: &str, fallback: Value| raw.get(key).cloned().unwrap_or(fallback);
    json!({
        "settings": settings,
        "combos": crate::dashboard_api::sanitize_secret_value(&section("combos", json!([]))),
        "comboStrategies": crate::dashboard_api::sanitize_secret_value(&section("comboStrategies", json!({}))),
        "comboMeta": crate::dashboard_api::sanitize_secret_value(&section("comboMeta", json!({}))),
        "modelAliases": crate::dashboard_api::sanitize_secret_value(&section("modelAliases", json!({}))),
        "customModels": sanitize_secret_fields(&section("customModels", json!({}))),
        "disabledModels": crate::dashboard_api::sanitize_secret_value(&section("disabledModels", json!({}))),
        "modelCapsOverrides": crate::dashboard_api::sanitize_secret_value(&section("modelCapsOverrides", json!({}))),
        "providerOverrides": crate::dashboard_api::sanitize_secret_value(&section("providerOverrides", json!({}))),
        "connectionState": sanitize_secret_fields(&section("connectionState", json!({}))),
        "notifications": section("notifications", json!([])),
    })
}

/// `POST /api/settings/database` restore: only this
/// router's sections land; Go sections for keys, proxy
/// pools, provider connections/nodes and pricing are
/// ignored and reported, never restored. Secrets inside an
/// import are dropped, never echoed. `dryRun` validates and
/// reports without persisting.
#[allow(clippy::items_after_statements, clippy::too_many_lines)]
pub fn database_import(raw: &Map<String, Value>, body: &str, dry_run: bool) -> WriteOutcome {
    let flat = |status: u16, message: &str| WriteOutcome {
        status,
        body: json!({ "error": message }),
        raw: None,
    };
    if body.as_bytes().starts_with(b"PK\x03\x04") {
        return flat(400, "zip backups are not supported; import the JSON backup");
    }
    let Some(payload) = parse_object(body) else {
        return flat(400, "Invalid database payload");
    };
    // Activity/usage sections are reported ignored, never
    // silently dropped (A1): Go backups exclude usage tables,
    // and restoring history is not a config-import side effect.
    const IGNORED: [&str; 11] = [
        "apiKeys",
        "proxyPools",
        "providerConnections",
        "providerNodes",
        "mitmAlias",
        "pricing",
        "modelGroups",
        "scope",
        "activity",
        "usageHistory",
        "requestDetails",
    ];
    let ignored: Vec<String> = IGNORED
        .iter()
        .filter(|key| payload.contains_key(**key))
        .map(|key| (*key).to_string())
        .collect();
    let mut next = raw.clone();
    let mut restored: Vec<String> = Vec::new();
    if let Some(settings) = payload.get("settings").and_then(Value::as_object) {
        for (key, value) in settings {
            // Sections restore through their own validated
            // paths below; a settings blob must not smuggle
            // them (or the ignored key sections) past that.
            if EXPORT_SECRET_KEYS.contains(&key.as_str())
                || EXPORT_SECTIONS.contains(&key.as_str())
                || IGNORED.contains(&key.as_str())
                || matches!(
                    key.as_str(),
                    "newPassword" | "connectionState" | "notifications"
                )
            {
                continue;
            }
            next.insert(
                key.clone(),
                crate::dashboard_api::sanitize_secret_value(value),
            );
        }
        restored.push("settings".to_string());
    }
    for key in EXPORT_SECTIONS {
        if let Some(value) = payload.get(key) {
            // Header overrides re-validate on the way in: a
            // backup must not smuggle a blocked header.
            if key == "providerOverrides" {
                let Some(all) = value.as_object() else {
                    return flat(400, "Invalid database payload");
                };
                let mut clean_all = Map::new();
                for (provider, entry) in all {
                    let headers = entry
                        .get("headers")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    match normalize_overrides(&headers) {
                        Ok(clean) if !clean.is_empty() => {
                            clean_all
                                .insert(canonical_provider(provider), json!({ "headers": clean }));
                        }
                        Ok(_) => {}
                        Err(message) => return flat(400, &message),
                    }
                }
                next.insert(key.to_string(), Value::Object(clean_all));
            } else if key == "modelCapsOverrides" {
                let Some(all) = value.as_object() else {
                    return flat(400, "Invalid database payload");
                };
                let mut clean_all = Map::new();
                for (provider, models) in all {
                    let Some(models) = models.as_object() else {
                        continue;
                    };
                    let mut clean_models = Map::new();
                    for (model, caps) in models {
                        if let Some(caps) = caps.as_object() {
                            let clean = normalize_caps_override(caps);
                            if !clean.is_empty() {
                                clean_models.insert(model.clone(), Value::Object(clean));
                            }
                        }
                    }
                    if !clean_models.is_empty() {
                        clean_all.insert(canonical_provider(provider), Value::Object(clean_models));
                    }
                }
                next.insert(key.to_string(), Value::Object(clean_all));
            } else if key == "combos" {
                // Go backup rows carry id/kind/matchRules columns;
                // this store keys combos by name and keeps the
                // rest in comboMeta.
                if let Some(rows) = value.as_array() {
                    let mut clean_rows = Vec::new();
                    let mut meta = next
                        .get("comboMeta")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    for row in rows.iter().filter_map(Value::as_object) {
                        let Some(name) = row.get("name").and_then(Value::as_str) else {
                            continue;
                        };
                        clean_rows.push(json!({
                            "name": name,
                            "models": row.get("models").cloned().unwrap_or_else(|| json!([])),
                        }));
                        let mut entry = Map::new();
                        for field in ["kind", "customPrompt", "matchRules", "fallbackStatusCodes"] {
                            if let Some(field_value) = row.get(field)
                                && !field_value.is_null()
                                && field_value.as_str() != Some("")
                                && field_value.as_array().is_none_or(|items| !items.is_empty())
                            {
                                entry.insert(field.to_string(), field_value.clone());
                            }
                        }
                        if !entry.is_empty() {
                            meta.insert(name.to_string(), Value::Object(entry));
                        }
                    }
                    next.insert(key.to_string(), Value::Array(clean_rows));
                    if !meta.is_empty() {
                        next.insert("comboMeta".to_string(), Value::Object(meta));
                    }
                } else {
                    next.insert(key.to_string(), value.clone());
                }
            } else if key == "modelAliases" {
                // The store keeps alias targets JSON-quoted (the
                // kv shape); a Go backup carries them bare.
                if let Some(aliases) = value.as_object() {
                    let clean: Map<String, Value> = aliases
                        .iter()
                        .map(|(alias, target)| {
                            let stored = match target.as_str() {
                                Some(text) if serde_json::from_str::<String>(text).is_err() => {
                                    json!(serde_json::to_string(text).unwrap_or_default())
                                }
                                _ => target.clone(),
                            };
                            (alias.clone(), stored)
                        })
                        .collect();
                    next.insert(key.to_string(), Value::Object(clean));
                } else {
                    next.insert(key.to_string(), value.clone());
                }
            } else if key == "customModels" {
                // Go backups list custom models; the store maps
                // them by providerAlias|id|type.
                if let Some(rows) = value.as_array() {
                    let mut clean = Map::new();
                    for row in rows.iter().filter_map(Value::as_object) {
                        let alias = row
                            .get("providerAlias")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let id = row.get("id").and_then(Value::as_str).unwrap_or_default();
                        let kind = row
                            .get("type")
                            .and_then(Value::as_str)
                            .filter(|kind| !kind.is_empty())
                            .unwrap_or("llm");
                        clean.insert(
                            format!("{alias}|{id}|{kind}"),
                            sanitize_secret_fields(&Value::Object(row.clone())),
                        );
                    }
                    next.insert(key.to_string(), Value::Object(clean));
                } else {
                    next.insert(key.to_string(), sanitize_secret_fields(value));
                }
            } else {
                next.insert(key.to_string(), value.clone());
            }
            restored.push(key.to_string());
        }
    }
    for key in ["connectionState", "notifications"] {
        if let Some(value) = payload.get(key) {
            let value = if key == "connectionState" {
                sanitize_secret_fields(value)
            } else {
                value.clone()
            };
            next.insert(key.to_string(), value);
            restored.push(key.to_string());
        }
    }
    if dry_run {
        return ok_no_write(json!({
            "success": true,
            "dryRun": true,
            "restored": restored,
            "ignored": ignored,
        }));
    }
    ok(
        json!({ "success": true, "restored": restored, "ignored": ignored }),
        next,
    )
}

// ---------- logo ----------

/// Accepted logo extensions -> media type (Go map).
pub const LOGO_EXTENSIONS: [(&str, &str); 5] = [
    (".png", "image/png"),
    (".svg", "image/svg+xml"),
    (".webp", "image/webp"),
    (".jpg", "image/jpeg"),
    (".jpeg", "image/jpeg"),
];
/// Logo size cap (2MiB).
pub const LOGO_MAX_BYTES: usize = 2 << 20;

/// Media type for a logo extension, if accepted.
#[must_use]
pub fn logo_media_type(ext: &str) -> Option<&'static str> {
    LOGO_EXTENSIONS
        .iter()
        .find(|(candidate, _)| *candidate == ext)
        .map(|(_, media)| *media)
}

/// One parsed multipart file part.
pub struct LogoUpload {
    pub ext: String,
    pub bytes: Vec<u8>,
}

/// Minimal multipart/form-data reader for the single `file`
/// field (no new dependency for one upload slot). Errors
/// are Go's messages.
#[allow(clippy::result_large_err, clippy::too_many_lines)]
pub fn parse_logo_multipart(content_type: &str, body: &[u8]) -> Result<LogoUpload, WriteOutcome> {
    let boundary = content_type
        .split(';')
        .find_map(|part| part.trim().strip_prefix("boundary="))
        .map(|value| value.trim_matches('"').to_string());
    let Some(boundary) = boundary.filter(|b| !b.is_empty()) else {
        return Err(error(
            400,
            "failed to parse multipart form: no multipart boundary",
        ));
    };
    let delimiter = format!("--{boundary}").into_bytes();
    let mut parts: Vec<&[u8]> = Vec::new();
    let mut start = 0;
    while let Some(pos) = find_subslice(&body[start..], &delimiter) {
        let at = start + pos;
        if at > start {
            parts.push(&body[start..at]);
        }
        start = at + delimiter.len();
    }
    parts.push(&body[start..]);
    for part in parts {
        let part = part
            .strip_prefix(b"\r\n")
            .or_else(|| part.strip_prefix(b"\n"))
            .unwrap_or(part);
        let Some(split) = find_subslice(part, b"\r\n\r\n")
            .map(|at| (at, at + 4))
            .or_else(|| find_subslice(part, b"\n\n").map(|at| (at, at + 2)))
        else {
            continue;
        };
        let headers = String::from_utf8_lossy(&part[..split.0]).to_ascii_lowercase();
        if !headers.contains("name=\"file\"") {
            continue;
        }
        let filename = headers
            .split("filename=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .unwrap_or_default();
        let ext = filename
            .rsplit('.')
            .next()
            .map_or_else(String::new, |ext| format!(".{}", ext.to_ascii_lowercase()));
        if logo_media_type(&ext).is_none() {
            return Err(error(400, "logo must be a PNG, SVG, WebP or JPEG image"));
        }
        let mut bytes = &part[split.1..];
        if let Some(stripped) = bytes.strip_suffix(b"\r\n") {
            bytes = stripped;
        } else if let Some(stripped) = bytes.strip_suffix(b"\n") {
            bytes = stripped;
        }
        if bytes.len() > LOGO_MAX_BYTES {
            return Err(error(400, "logo must be 2 MB or smaller"));
        }
        return Ok(LogoUpload {
            ext,
            bytes: bytes.to_vec(),
        });
    }
    Err(error(400, "missing 'file' field in multipart form"))
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

// ---------- version ----------

/// `GET /api/version/check`: honest no-self-update shape.
/// `latest`/`download_url`/`note` come from the edge's
/// allowlisted GitHub check; failure leaves latest ==
/// current, `hasUpdate: false`, and a note.
#[must_use]
pub fn version_check_view(
    current: &str,
    latest: Option<&str>,
    download_url: &str,
    note: &str,
    os: &str,
    arch: &str,
    now_ms: i64,
) -> Value {
    let latest = latest.unwrap_or(current);
    let has_update = version_is_newer(latest, current);
    let mut view = json!({
        "currentVersion": current,
        "latestVersion": latest,
        "hasUpdate": has_update,
        "downloadUrl": if has_update { download_url } else { "" },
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
    });
    if !note.is_empty() {
        view["note"] = json!(note);
    }
    view
}

/// Semver-ish `latest > current` (numeric dotted parts,
/// leading `v` ignored; unparseable is never newer).
#[must_use]
pub fn version_is_newer(latest: &str, current: &str) -> bool {
    let parse = |text: &str| -> Option<Vec<u64>> {
        text.trim()
            .trim_start_matches('v')
            .split(['-', '+'])
            .next()?
            .split('.')
            .map(|part| part.parse::<u64>().ok())
            .collect()
    };
    match (parse(latest), parse(current)) {
        (Some(mut latest), Some(mut current)) => {
            let len = latest.len().max(current.len());
            latest.resize(len, 0);
            current.resize(len, 0);
            latest > current
        }
        _ => false,
    }
}

// ---------- recording dispatcher ----------

/// Stub-sweep ops for `dashboard_writes::apply_write_json`.
/// Input fields mirror that dispatcher (`raw`, `body`,
/// `id`, `provider`, `key`, `query`, plus `nowMs`).
#[must_use]
#[allow(clippy::too_many_arguments)] // dispatcher fields
pub fn apply_stub_op(
    op: &str,
    raw: &Map<String, Value>,
    body: &str,
    id: &str,
    provider: &str,
    key: &str,
    query: &dyn Fn(&str) -> Option<String>,
    now_ms: i64,
) -> Option<WriteOutcome> {
    let outcome = match op {
        "connection_update" => crate::proxy::connection_update_with_pools(raw, id, body),
        "connection_reorder" => connection_reorder(raw, id, body),
        "connection_create" | "connection_delete" | "provider_validate" => gap(CUSTOM_GAP),
        "node_availability" => node_availability(body),
        "node_validate" => match node_validate(body) {
            NodeValidate::Done(outcome) => outcome,
            NodeValidate::Probe { .. } => {
                ok_no_write(json!({ "valid": false, "error": "probe", "method": "models" }))
            }
        },
        "node_create" | "node_update" | "node_delete" | "node_limits" | "node_quota" => {
            gap(CUSTOM_GAP)
        }
        "overrides_get" => overrides_get(raw, provider),
        "overrides_put" => overrides_put(raw, provider, body),
        "caps_get" => caps_get(raw, provider, key, detected_caps(None)),
        "caps_put" => caps_put(raw, provider, key, body, detected_caps(None)),
        "notifications" => notifications_action(raw, body, now_ms),
        "notifications_view" => ok_no_write(notifications_view(
            raw,
            query("unread").as_deref() == Some("1"),
        )),
        "proxy_pools" => ok_no_write(proxy_pools_view()),
        "proxy_pool_write" => gap(PROXY_GAP),
        "jailbreak_catalog" => ok_no_write(jailbreak_catalog_view(vec![])),
        "tunnel_status" => ok_no_write(tunnel_status_view()),
        "tunnel_write" => gap(TUNNEL_GAP),
        "model_test" => match model_test_validate(body) {
            Ok(model) => ok_no_write(json!({ "model": model })),
            Err(outcome) => outcome,
        },
        "combo_test_models" => match combo_test_models(raw, id, body) {
            Ok(models) => ok_no_write(json!({ "models": models })),
            Err(outcome) => outcome,
        },
        "currency_validate" => match currency_refresh_validate(body) {
            Ok((code, codes, _)) => ok_no_write(json!({ "code": code, "codes": codes })),
            Err(outcome) => outcome,
        },
        "database_export" => ok_no_write(database_export(raw)),
        "database_import" => database_import(raw, body, query("dryRun").as_deref() == Some("1")),
        "version_check" => ok_no_write(version_check_view(
            "0.1.0", None, "", "", "linux", "x86_64", now_ms,
        )),
        "version_update" | "version_shutdown" => {
            gap("self-update and shutdown are not implemented yet")
        }
        _ => return None,
    };
    Some(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(text: &str) -> Map<String, Value> {
        serde_json::from_str(text).expect("raw map")
    }

    #[test]
    fn connection_toggle_reorder_and_gaps() {
        let base = raw("{}");
        let out = connection_update(&base, "kilocode", r#"{"isActive":false}"#);
        assert_eq!(
            out.body,
            json!({ "status": "ok", "id": "kilocode", "isActive": false })
        );
        let state = out.raw.expect("persisted");
        assert_eq!(connection_flags(&state, "kilocode"), (false, 2));
        // Device probe 2026-12-22: the UI toggles numeric
        // 1/0 (list emits isActive as 1/0); 0 must land.
        let off = connection_update(&base, "kilocode", r#"{"isActive":0}"#);
        assert_eq!(
            off.body,
            json!({ "status": "ok", "id": "kilocode", "isActive": false })
        );
        let off_state = off.raw.expect("persisted");
        assert_eq!(connection_flags(&off_state, "kilocode"), (false, 2));
        let on = connection_update(&off_state, "kilocode", r#"{"isActive":1}"#);
        assert_eq!(on.body["isActive"], json!(true));
        assert_eq!(
            connection_flags(&on.raw.expect("persisted"), "kilocode"),
            (true, 2)
        );
        // String spellings + media flags, same falsy class.
        let media = connection_update(
            &base,
            "opencode",
            r#"{"isActive":"0","mediaEnabled":0,"isMediaActive":"false"}"#,
        );
        assert_eq!(media.body["isActive"], json!(false));
        assert_eq!(media.body["mediaEnabled"], json!(false));
        let media_state = media.raw.expect("persisted");
        assert!(!connection_flags(&media_state, "opencode").0);
        assert!(!connection_media_active(&media_state, "opencode"));
        let renamed = connection_update(
            &state,
            "opencode",
            r#"{"name":"Zen","priority":5,"note":" hi "}"#,
        );
        assert_eq!(renamed.body["mediaEnabled"], json!(true));
        let state = renamed.raw.expect("persisted");
        assert_eq!(connection_flags(&state, "opencode"), (true, 5));
        assert_eq!(connection_update(&base, "openai", "{}").status, 501);
        assert_eq!(
            connection_update(&base, "opencode", r#"{"apiKey":"x"}"#).status,
            400
        );
        assert_eq!(
            connection_update(&base, "opencode", r#"{"proxyPoolId":"p1"}"#).body["error"]["message"],
            json!("Proxy pool not found")
        );
        let reordered = connection_reorder(&base, "kilocode", r#"{"direction":"up"}"#);
        assert_eq!(
            reordered.body["connections"],
            json!(["kilocode", "opencode"])
        );
        let state = reordered.raw.expect("persisted");
        assert_eq!(connection_flags(&state, "kilocode").1, 1);
        assert_eq!(
            connection_reorder(&base, "opencode", r#"{"direction":"sideways"}"#).status,
            400
        );
    }

    #[test]
    fn node_validate_guards_and_availability() {
        let verdict = |body: &str| match node_validate(body) {
            NodeValidate::Done(outcome) => outcome.body,
            NodeValidate::Probe { .. } => json!({ "probe": true }),
        };
        assert_eq!(
            verdict("{}")["error"],
            json!("Base URL and API key required")
        );
        assert_eq!(
            verdict(r#"{"baseUrl":"ftp://x","apiKey":"k"}"#)["error"],
            json!("Invalid URL format")
        );
        for url in [
            "http://169.254.169.254/latest",
            "http://127.0.0.1:11434/v1",
            "http://10.0.0.5/v1",
            "https://metadata.google.internal/",
            "http://[::ffff:127.0.0.1]/v1",
            "http://localhost:8080/v1",
        ] {
            let body = format!(r#"{{"baseUrl":"{url}","apiKey":"k"}}"#);
            assert_eq!(verdict(&body)["error"], json!("URL not allowed"), "{url}");
        }
        assert_eq!(
            verdict(r#"{"baseUrl":"https://api.example.com/v1","apiKey":"k"}"#),
            json!({ "probe": true })
        );
        assert_eq!(node_validate_verdict(200), json!({ "valid": true }));
        assert_eq!(
            node_validate_verdict(401)["error"],
            json!("API key unauthorized")
        );
        let availability = node_availability(r#"{"prefix":"oc","urlSuffix":"my-node"}"#);
        assert_eq!(availability.body["prefix"]["status"], json!("taken"));
        assert_eq!(
            availability.body["urlSuffix"]["providerId"],
            json!("openai-compatible-chat-my-node")
        );
        let empty = node_availability("{}");
        assert_eq!(empty.body["prefix"]["status"], json!("automatic"));
        assert_eq!(empty.body["urlSuffix"]["status"], json!("random"));
    }

    #[test]
    fn overrides_validation_and_clear() {
        let base = raw("{}");
        let out = overrides_put(&base, "kc", r#"{"headers":{"x-custom":"1","X-Other":"2"}}"#);
        assert_eq!(out.body["provider"], json!("kilocode"));
        assert_eq!(out.body["headers"]["X-Custom"], json!("1"));
        let state = out.raw.expect("persisted");
        let view = overrides_get(&state, "kilocode");
        assert_eq!(view.body["headers"]["X-Other"], json!("2"));
        assert_eq!(view.body["blockedHeaders"][0], json!("authorization"));
        for (body, needle) in [
            (
                r#"{"headers":{"authorization":"Bearer x"}}"#,
                "cannot be overridden",
            ),
            (r#"{"headers":{"bad name":"x"}}"#, "invalid header name"),
            (
                r#"{"headers":{"X-A":"1","x-a":"2"}}"#,
                "conflicting case-variant",
            ),
        ] {
            let out = overrides_put(&base, "kilocode", body);
            assert_eq!(out.status, 400, "{body}");
            assert!(
                out.body["error"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains(needle)),
                "{body}"
            );
        }
        let many = (0..21)
            .map(|i| format!(r#""X-{i}":"v""#))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            overrides_put(&base, "kilocode", &format!(r#"{{"headers":{{{many}}}}}"#)).status,
            400
        );
        let cleared = overrides_put(&state, "kilocode", r#"{"headers":{}}"#);
        assert!(
            cleared
                .raw
                .expect("persisted")
                .get("providerOverrides")
                .is_none()
        );
    }

    #[test]
    fn caps_sparse_normalize_and_round_trip() {
        let base = raw("{}");
        let out = caps_put(
            &base,
            "oc",
            "big-pickle",
            r#"{"capsOverride":{"vision":true,"contextWindow":"262144","maxOutput":0,"bogus":1,"tools":"yes"}}"#,
            detected_caps(None),
        );
        assert_eq!(
            out.body["capsOverride"],
            json!({ "vision": true, "contextWindow": 262_144 })
        );
        let state = out.raw.expect("persisted");
        let view = caps_get(&state, "opencode", "big-pickle", detected_caps(None));
        assert_eq!(view.body["capsOverride"]["vision"], json!(true));
        assert_eq!(view.body["maxTokens"], json!(10_000_000));
        assert_eq!(view.body["detected"]["contextWindow"], json!(128_000));
        let cleared = caps_put(
            &state,
            "opencode",
            "big-pickle",
            r#"{"capsOverride":{}}"#,
            detected_caps(None),
        );
        assert!(
            cleared
                .raw
                .expect("persisted")
                .get("modelCapsOverrides")
                .is_none()
        );
    }

    #[test]
    fn notifications_lifecycle() {
        let base = raw("{}");
        assert_eq!(
            notifications_view(&base, false),
            json!({ "events": [], "unread": 0 })
        );
        let created = notifications_action(
            &base,
            r#"{"action":"event","kind":"job","subject":"sync","title":"Done"}"#,
            1_700_000_000_000,
        );
        assert_eq!(created.body, json!({ "ok": true, "id": 1 }));
        let state = created.raw.expect("persisted");
        // Dedupe while unread.
        let again = notifications_action(
            &state,
            r#"{"action":"event","kind":"job","subject":"sync","title":"Done again"}"#,
            1_700_000_001_000,
        );
        assert_eq!(again.body["id"], json!(1));
        assert!(again.raw.is_none());
        let view = notifications_view(&state, true);
        assert_eq!(view["unread"], json!(1));
        assert_eq!(view["events"][0]["detail"], Value::Null);
        assert_eq!(
            notifications_action(&state, r#"{"action":"read","id":99}"#, 0).status,
            404
        );
        let cleared = notifications_action(
            &state,
            r#"{"action":"clear-subject","kind":"job","subject":"sync"}"#,
            0,
        );
        assert_eq!(cleared.body["cleared"], json!(1));
        let state = cleared.raw.expect("persisted");
        assert_eq!(notifications_view(&state, false)["unread"], json!(0));
        assert_eq!(
            notifications_action(&state, r#"{"action":"bogus"}"#, 0).body["error"],
            json!("Unknown action")
        );
    }

    #[test]
    fn model_test_and_combo_validation() {
        assert_eq!(
            model_test_validate(r#"{"model":"oc/big-pickle"}"#).expect("model"),
            "oc/big-pickle"
        );
        let media = model_test_validate(r#"{"model":"x","kind":"image"}"#).expect_err("media gap");
        assert_eq!(media.status, 200);
        assert_eq!(media.body["ok"], json!(false));
        assert_eq!(
            model_test_validate(r#"{"model":"x","kind":"bogus"}"#)
                .expect_err("unknown kind")
                .status,
            400
        );
        assert_eq!(strip_lane_prefix("kc/kilo-auto/free"), "kilo-auto/free");
        let base = raw(r#"{"combos":[{"name":"fast","models":["big-pickle"]}]}"#);
        assert_eq!(
            combo_test_models(&base, "fast", "").expect("persisted"),
            vec!["big-pickle".to_string()]
        );
        assert_eq!(
            combo_test_models(&base, "draft", r#"{"models":["a"," b "]}"#).expect("draft"),
            vec!["a".to_string(), "b".to_string()]
        );
        assert_eq!(
            combo_test_models(&base, "nope", "")
                .expect_err("404")
                .status,
            404
        );
    }

    #[test]
    fn sync_lanes_and_deprecation_clear() {
        assert_eq!(sync_lanes(""), Some(vec!["opencode", "kilocode"]));
        assert_eq!(sync_lanes("kc"), Some(vec!["kilocode"]));
        assert_eq!(sync_lanes("openai"), None);
        let base = raw(
            r#"{"modelDeprecations":{"opencode/big-pickle":{"provider":"opencode","model":"big-pickle"},"kilocode/x":{"provider":"kilocode","model":"x"}}}"#,
        );
        let (next, revived) =
            clear_live_deprecations(&base, "opencode", &["big-pickle".to_string()]);
        assert_eq!(revived, 1);
        let next = next.expect("changed");
        assert!(
            next["modelDeprecations"]
                .get("opencode/big-pickle")
                .is_none()
        );
        assert!(next["modelDeprecations"].get("kilocode/x").is_some());
    }

    #[test]
    fn currency_validate_and_apply() {
        assert!(currency_refresh_validate(r#"{"code":"idr","codes":["IDR","usd","IDR"]}"#).is_ok());
        assert_eq!(
            currency_refresh_validate(r#"{"code":"ID","codes":["IDR"]}"#)
                .expect_err("bad code")
                .status,
            400
        );
        let base =
            raw(r#"{"displayCurrency":{"code":"IDR","rates":{"VND":25000},"showBoth":true}}"#);
        let fetched: Map<String, Value> =
            serde_json::from_str(r#"{"IDR":16400}"#).expect("fetched");
        let out = currency_refresh_apply(
            &base,
            "IDR",
            &["IDR".to_string(), "VND".to_string()],
            None,
            &fetched,
            CURRENCY_SOURCES[0],
            1_700_000_000_000,
        );
        assert_eq!(out.body["ratesStored"], json!(1));
        assert_eq!(out.body["ratesMissing"], json!(["VND"]));
        assert_eq!(out.body["displayCurrency"]["rates"]["VND"], json!(25000.0));
        assert_eq!(out.body["displayCurrency"]["showBoth"], json!(true));
    }

    #[test]
    fn export_strips_secrets_import_ignores_key_sections() {
        let base = raw(
            r#"{"theme":"dark","kiloApiKey":"synthetic-secret","combos":[{"name":"fast","models":["big-pickle"]}],"connectionState":{"opencode":{"isActive":false}}}"#,
        );
        let exported = database_export(&base);
        assert!(!exported.to_string().contains("synthetic-secret"));
        assert_eq!(exported["settings"]["theme"], json!("dark"));
        assert_eq!(exported["combos"][0]["name"], json!("fast"));
        let imported = database_import(
            &raw("{}"),
            r#"{"settings":{"theme":"light","kiloApiKey":"imported-secret"},"apiKeys":[{"key":"k"}],"proxyPools":[{"id":"p"}],"combos":[{"name":"slow","models":["x"]}]}"#,
            false,
        );
        assert_eq!(imported.body["ignored"], json!(["apiKeys", "proxyPools"]));
        let state = imported.raw.expect("persisted");
        assert_eq!(state["theme"], json!("light"));
        assert!(state.get("kiloApiKey").is_none());
        assert!(!imported.body.to_string().contains("imported-secret"));
        let dry = database_import(&base, r#"{"settings":{"theme":"light"}}"#, true);
        assert_eq!(dry.body["dryRun"], json!(true));
        assert!(dry.raw.is_none());
        assert_eq!(database_import(&base, "not json", false).status, 400);
    }

    #[test]
    fn mitm_and_override_secret_plants_strip_everywhere() {
        // Pre-existing mitmSudoEncrypted + token plants +
        // x-api-key override: settings/export strip, import
        // plant drops, override read/persist strip.
        let base = raw(
            r#"{"theme":"dark","mitmSudoEncrypted":"synthetic-mitm","authToken":"synthetic-auth","nested":{"apiKey":"synthetic-nested","keep":1},"providerOverrides":{"kilocode":{"headers":{"x-api-key":"synthetic-override","X-Custom":"1"}}}}"#,
        );
        let exported = database_export(&base).to_string();
        for marker in [
            "synthetic-mitm",
            "synthetic-auth",
            "synthetic-nested",
            "synthetic-override",
        ] {
            assert!(!exported.contains(marker), "{marker} in {exported}");
        }
        assert!(exported.contains("X-Custom"));
        let headers = override_headers(&base, "kilocode");
        assert!(!headers.contains_key("x-api-key"));
        assert_eq!(headers["X-Custom"], json!("1"));
        let mut persisted = base.clone();
        strip_blocked_overrides(&mut persisted);
        assert!(
            !Value::Object(persisted)
                .to_string()
                .contains("synthetic-override")
        );
        let imported = database_import(
            &raw("{}"),
            r#"{"settings":{"theme":"light","mitmSudoEncrypted":"planted-mitm","accessToken":"planted-access","nested":{"refreshToken":"planted-refresh","keep":2}},"providerOverrides":{"kilocode":{"headers":{"x-api-key":"planted-override"}}}}"#,
            false,
        );
        // Blocked override header in an import refuses named.
        assert_eq!(imported.status, 400);
        let imported = database_import(
            &raw("{}"),
            r#"{"settings":{"theme":"light","mitmSudoEncrypted":"planted-mitm","accessToken":"planted-access","nested":{"refreshToken":"planted-refresh","keep":2}}}"#,
            false,
        );
        assert_eq!(imported.status, 200);
        let state = imported.raw.expect("persisted");
        let text = serde_json::Value::Object(state).to_string();
        for marker in ["planted-mitm", "planted-access", "planted-refresh"] {
            assert!(!text.contains(marker), "{marker} in {text}");
        }
        assert!(text.contains("\"keep\":2"));
    }

    #[test]
    fn logo_multipart_and_version() {
        let body = b"--abc\r\nContent-Disposition: form-data; name=\"file\"; filename=\"logo.png\"\r\nContent-Type: image/png\r\n\r\nPNGDATA\r\n--abc--\r\n";
        let upload = parse_logo_multipart("multipart/form-data; boundary=abc", body)
            .unwrap_or_else(|_| panic!("upload parses"));
        assert_eq!(upload.ext, ".png");
        assert_eq!(upload.bytes, b"PNGDATA");
        assert!(parse_logo_multipart("multipart/form-data; boundary=abc", b"--abc--\r\n").is_err());
        assert!(version_is_newer("v0.2.0", "0.1.0"));
        assert!(!version_is_newer("0.1.0", "0.1.0"));
        let view = version_check_view("0.1.0", None, "", "offline", "linux", "x86_64", 0);
        assert_eq!(view["hasUpdate"], json!(false));
        assert_eq!(view["arch"], json!("amd64"));
        assert_eq!(view["note"], json!("offline"));
    }
}
