//! The Rust port of the models/misc dashboard read handlers,
//! recorded through the state-JSON wrappers in
//! `models_record_export.go` (installed into the throwaway
//! 9router-go copy). Each function takes the same state JSON
//! the Go wrapper seeds its temp DB / registry / log buffer
//! from and returns the canonical JSON the wrapper returns.
//!
//! Scope is this router's two lanes: the static opencode and
//! kilocode catalogs below are the registry rows the handlers
//! publish for them; other providers appear only where a shape
//! needs them (route-check verdicts, connections count).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

const BAD_STATE: &str = "{\"error\":\"bad state\"}";

// ---------- canonical JSON ----------

/// Canonical form matching the Go wrapper: object keys sorted
/// recursively, numbers through float64 (integral values print
/// without a fraction).
fn canonical(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(&mut out, value);
    out
}

fn write_canonical(out: &mut String, value: &Value) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String((*key).clone()).to_string());
                out.push(':');
                write_canonical(out, &map[*key]);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(out, item);
            }
            out.push(']');
        }
        Value::Number(number) => {
            let f = number.as_f64().unwrap_or(0.0);
            if f == f.trunc() && f.abs() < 1e21 {
                // Go encoding/json prints integral float64
                // in decimal below 1e21.
                out.push_str(&format!("{f:.0}"));
            } else {
                out.push_str(&Value::from(f).to_string());
            }
        }
        other => out.push_str(&other.to_string()),
    }
}

/// Go strings.ToLower: per-rune simple mapping, with
/// U+0130 folding to plain i.
fn go_lower(text: &str) -> String {
    text.chars()
        .flat_map(|ch| {
            if ch == '\u{130}' {
                vec!['i']
            } else {
                ch.to_lowercase().collect()
            }
        })
        .collect()
}

fn parse_state(state: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(state).ok()? {
        Value::Object(map) => Some(map),
        Value::Null => Some(Map::new()),
        _ => None,
    }
}

// ---------- static lane catalogs (registry rows) ----------

struct Caps {
    vision: bool,
    search: bool,
    reasoning: bool,
    jailbreak: bool,
    context_window: i64,
    max_output: i64,
    thinking_levels: &'static [&'static str],
    free: bool,
}

const fn caps(
    vision: bool,
    search: bool,
    reasoning: bool,
    context_window: i64,
    max_output: i64,
    thinking_levels: &'static [&'static str],
    free: bool,
) -> Caps {
    Caps {
        vision,
        search,
        reasoning,
        jailbreak: false,
        context_window,
        max_output,
        thinking_levels,
        free,
    }
}

const SPARK_LEVELS: &[&str] = &["minimal", "low", "medium", "high", "xhigh"];
const CLAUDE_LEVELS: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];
const GEMINI_LEVELS: &[&str] = &["none", "low", "medium", "high"];

/// opencode static catalog in published order.
const OC_CATALOG: &[(&str, Caps)] = &[
    (
        "muse-spark-1.2-contributor-free",
        caps(true, false, true, 1_048_576, 131_072, SPARK_LEVELS, true),
    ),
    (
        "muse-spark-1.3-contributor-free",
        caps(true, false, true, 1_048_576, 131_072, SPARK_LEVELS, true),
    ),
    (
        "muse-ember-1.1-free",
        caps(true, false, true, 1_048_576, 270_000, SPARK_LEVELS, true),
    ),
    (
        "union-alpha",
        caps(true, false, false, 262_144, 131_072, &[], false),
    ),
    (
        "jev-1.13-free",
        caps(false, false, false, 64_000, 32_000, &[], true),
    ),
];

/// kilocode static catalog in published order.
const KC_CATALOG: &[(&str, Caps)] = &[
    (
        "anthropic/claude-sonnet-4-20250514",
        caps(true, true, true, 200_000, 8_192, CLAUDE_LEVELS, false),
    ),
    (
        "anthropic/claude-opus-4-20250514",
        caps(true, true, true, 200_000, 8_192, CLAUDE_LEVELS, false),
    ),
    (
        "google/gemini-2.5-pro",
        caps(true, true, true, 1_048_576, 65_536, GEMINI_LEVELS, false),
    ),
    (
        "google/gemini-2.5-flash",
        caps(true, true, true, 1_048_576, 65_536, GEMINI_LEVELS, false),
    ),
    (
        "openai/gpt-4.1",
        caps(true, false, false, 1_000_000, 32_768, &[], false),
    ),
    (
        "openai/o3",
        caps(
            true,
            false,
            true,
            200_000,
            100_000,
            &["none", "minimal", "low", "medium", "high", "xhigh"],
            false,
        ),
    ),
    (
        "deepseek/deepseek-chat",
        caps(false, false, false, 128_000, 8_192, &[], false),
    ),
    (
        "deepseek/deepseek-reasoner",
        caps(false, false, true, 128_000, 8_192, &["high", "max"], false),
    ),
];

/// big-pickle is not in the static catalog; its capability
/// detail comes from the pattern table.
const BIG_PICKLE_CAPS: Caps = caps(
    false,
    false,
    true,
    200_000,
    32_000,
    &["none", "minimal", "low", "medium", "high", "xhigh"],
    true,
);

fn catalog_for(prefix: &str) -> &'static [(&'static str, Caps)] {
    if prefix == "kc" {
        KC_CATALOG
    } else {
        OC_CATALOG
    }
}

/// deepseek static catalog caps (foreign provider recorded
/// only so caps?provider=deepseek answers its real shape).
const DS_CATALOG: &[(&str, Caps)] = &[
    (
        "deepseek-chat",
        caps(false, false, false, 128_000, 8_192, &[], false),
    ),
    (
        "deepseek-flash",
        caps(
            true,
            false,
            true,
            128_000,
            64_000,
            &["none", "high", "max"],
            false,
        ),
    ),
    (
        "deepseek-reasoner",
        caps(false, false, true, 128_000, 8_192, &["high", "max"], false),
    ),
    (
        "deepseek-v4-flash",
        caps(
            false,
            false,
            true,
            1_000_000,
            384_000,
            &["none", "high", "max"],
            false,
        ),
    ),
    (
        "deepseek-v4-flash-vision-exp",
        caps(
            true,
            false,
            true,
            1_000_000,
            384_000,
            &["none", "high", "max"],
            false,
        ),
    ),
    (
        "deepseek-v4-pro",
        caps(
            false,
            false,
            true,
            1_000_000,
            384_000,
            &["none", "high", "max"],
            false,
        ),
    ),
    (
        "deepseek-v4-pro-max",
        caps(
            false,
            false,
            true,
            1_000_000,
            384_000,
            &["none", "high", "max"],
            false,
        ),
    ),
    (
        "deepseek-v4-pro-none",
        caps(
            false,
            false,
            true,
            1_000_000,
            384_000,
            &["none", "high", "max"],
            false,
        ),
    ),
    (
        "deepseek-v4.1-flash",
        caps(
            true,
            false,
            true,
            1_000_000,
            384_000,
            &["none", "low", "medium", "high", "xhigh", "max"],
            false,
        ),
    ),
];

fn caps_value(c: &Caps) -> Value {
    json!({
        "vision": c.vision,
        "search": c.search,
        "reasoning": c.reasoning,
        "jailbreak": c.jailbreak,
        "contextWindow": c.context_window,
        "maxOutput": c.max_output,
        "thinkingLevels": c.thinking_levels,
        "free": c.free,
    })
}

/// Canonical provider id for a spelling, when this port knows it.
fn canonical_provider(name: &str) -> Option<&'static str> {
    match name {
        "oc" | "opencode" => Some("opencode"),
        "kc" | "kilocode" => Some("kilocode"),
        "ds" | "deepseek" => Some("deepseek"),
        "claude" => Some("claude"),
        _ => None,
    }
}

fn alias_of(canonical: &str) -> &'static str {
    match canonical {
        "opencode" => "oc",
        "kilocode" => "kc",
        "deepseek" => "ds",
        _ => "",
    }
}

fn lane_prefix(canonical: &str) -> Option<&'static str> {
    match canonical {
        "opencode" => Some("oc"),
        "kilocode" => Some("kc"),
        _ => None,
    }
}

// ---------- state ----------

#[derive(Default)]
struct Combo {
    name: String,
    models: Vec<String>,
}

#[derive(Default)]
struct Connection {
    provider: String,
    is_active: i64,
    data: Value,
}

#[derive(Default)]
struct ReadsState {
    kv: BTreeMap<String, BTreeMap<String, String>>,
    settings: Option<Value>,
    combos: Vec<Combo>,
    connections: Vec<Connection>,
    latency: Vec<(String, String, i64, i64)>,
    caps_provider: Option<String>,
    deprecations_provider: String,
    route_id: Option<String>,
}

fn string_list(value: Option<&Value>) -> Option<Vec<String>> {
    match value {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                // Go []string decodes a null element as "".
                Value::Null => Some(String::new()),
                _ => item.as_str().map(str::to_string),
            })
            .collect(),
        Some(_) => None,
    }
}

fn int_value(value: Option<&Value>) -> Option<i64> {
    match value {
        None | Some(Value::Null) => Some(0),
        // Go int fields reject float literals (1000.0),
        // which serde_json parses as f64.
        Some(Value::Number(n)) => n.as_i64(),
        Some(_) => None,
    }
}

fn parse_reads_state(state: &str) -> Option<ReadsState> {
    let map = parse_state(state)?;
    let mut out = ReadsState::default();
    if let Some(kv) = map.get("kv")
        && !kv.is_null()
    {
        for (scope, rows) in kv.as_object()? {
            if rows.is_null() {
                out.kv.insert(scope.clone(), BTreeMap::new());
                continue;
            }
            let mut parsed = BTreeMap::new();
            for (key, value) in rows.as_object()? {
                parsed.insert(key.clone(), value.as_str()?.to_string());
            }
            out.kv.insert(scope.clone(), parsed);
        }
    }
    out.settings = map.get("settings").cloned().filter(|v| !v.is_null());
    if let Some(combos) = map.get("combos")
        && !combos.is_null()
    {
        for combo in combos.as_array()? {
            if combo.is_null() {
                out.combos.push(Combo::default());
                continue;
            }
            let obj = combo.as_object()?;
            let name = match obj.get("name") {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => return None,
            };
            out.combos.push(Combo {
                name,
                models: string_list(obj.get("models"))?,
            });
        }
    }
    // Duplicate combo names: the unique insert fails in the
    // wrapper and the later row never lands.
    let mut seen_names = BTreeSet::new();
    out.combos.retain(|c| seen_names.insert(c.name.clone()));
    if let Some(connections) = map.get("connections")
        && !connections.is_null()
    {
        for conn in connections.as_array()? {
            if conn.is_null() {
                out.connections.push(Connection {
                    is_active: 1,
                    ..Connection::default()
                });
                continue;
            }
            let obj = conn.as_object()?;
            let provider = match obj.get("provider") {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => return None,
            };
            let is_active = match obj.get("isActive") {
                None | Some(Value::Null) => 1,
                other => int_value(other)?,
            };
            out.connections.push(Connection {
                provider,
                is_active,
                data: obj.get("data").cloned().unwrap_or(Value::Null),
            });
        }
    }
    if let Some(latency) = map.get("latency")
        && !latency.is_null()
    {
        for row in latency.as_array()? {
            if row.is_null() {
                out.latency.push((String::new(), String::new(), 0, 0));
                continue;
            }
            let obj = row.as_object()?;
            let text = |key: &str| match obj.get(key) {
                None | Some(Value::Null) => Some(String::new()),
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => None,
            };
            out.latency.push((
                text("provider")?,
                text("model")?,
                int_value(obj.get("ttft"))?,
                int_value(obj.get("total"))?,
            ));
        }
    }
    out.caps_provider = match map.get("capsProvider") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return None,
    };
    out.deprecations_provider = match map.get("deprecationsProvider") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return None,
    };
    out.route_id = match map.get("routeId") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return None,
    };
    Some(out)
}

impl ReadsState {
    fn kv_scope(&self, scope: &str) -> BTreeMap<String, String> {
        self.kv.get(scope).cloned().unwrap_or_default()
    }
}

// ---------- custom models ----------

#[derive(Clone, Default)]
struct CustomModel {
    provider_alias: String,
    id: String,
    model_type: String,
    name: String,
    caps: BTreeMap<String, bool>,
    context_window: i64,
    max_output: i64,
}

/// `db.GetCustomModels`: rows decoded leniently, key fallback
/// for missing alias/id/type, rows without both dropped.
fn custom_models(state: &ReadsState) -> Vec<CustomModel> {
    let mut out = Vec::new();
    for (key, raw) in state.kv_scope("customModels") {
        let mut cm = CustomModel::default();
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) {
            let text = |k: &str| {
                obj.get(k)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            cm.provider_alias = text("providerAlias");
            cm.id = text("id");
            cm.model_type = text("type");
            cm.name = text("name");
            cm.context_window = int_value(obj.get("contextWindow")).unwrap_or(0);
            cm.max_output = int_value(obj.get("maxOutput")).unwrap_or(0);
            if let Some(Value::Object(caps)) = obj.get("caps") {
                for (name, flag) in caps {
                    if let Some(flag) = flag.as_bool() {
                        cm.caps.insert(name.clone(), flag);
                    }
                }
            }
        }
        if cm.provider_alias.is_empty() || cm.id.is_empty() {
            let mut parts: Vec<&str> = key.split('|').collect();
            if parts.len() < 2 {
                parts = key.split('/').collect();
            }
            if parts.len() >= 2 {
                if cm.provider_alias.is_empty() {
                    cm.provider_alias = parts[0].to_string();
                }
                if cm.id.is_empty() {
                    cm.id = parts[1].to_string();
                }
                if cm.model_type.is_empty() && parts.len() >= 3 {
                    cm.model_type = parts[2].to_string();
                }
            }
        }
        if !cm.id.is_empty() && !cm.provider_alias.is_empty() {
            out.push(cm);
        }
    }
    out
}

fn is_llm_custom(model_type: &str) -> bool {
    matches!(model_type, "" | "llm" | "chat" | "completion")
}

// ---------- disabled index ----------

/// `disabledModelIndex`: bucket sets with stripped-prefix
/// variants, aliased to canonical/alias keys when absent.
fn disabled_index(state: &ReadsState) -> BTreeMap<String, BTreeSet<String>> {
    let mut index: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (prov, raw) in state.kv_scope("disabledModels") {
        let Ok(ids) = serde_json::from_str::<Vec<String>>(&raw) else {
            continue;
        };
        let canon = canonical_provider(&prov).unwrap_or("");
        let alias = if canon.is_empty() {
            ""
        } else {
            alias_of(canon)
        };
        let mut set = BTreeSet::new();
        for id in ids {
            let id = id.trim();
            if id.is_empty() {
                continue;
            }
            set.insert(id.to_string());
            for prefix in [prov.as_str(), canon, alias] {
                if !prefix.is_empty()
                    && let Some(stripped) = id.strip_prefix(&format!("{prefix}/"))
                    && !stripped.is_empty()
                {
                    set.insert(stripped.to_string());
                }
            }
        }
        if set.is_empty() {
            continue;
        }
        index.insert(prov.clone(), set.clone());
        if !canon.is_empty() {
            index
                .entry(canon.to_string())
                .or_insert_with(|| set.clone());
        }
        if !alias.is_empty() {
            index.entry(alias.to_string()).or_insert(set);
        }
    }
    index
}

fn model_disabled(
    index: &BTreeMap<String, BTreeSet<String>>,
    provider: &str,
    model_id: &str,
) -> bool {
    let Some(set) = index.get(provider) else {
        return false;
    };
    if set.contains(model_id) || set.contains(&format!("{provider}/{model_id}")) {
        return true;
    }
    match model_id.find('/') {
        Some(slash) => set.contains(&model_id[slash + 1..]),
        None => false,
    }
}

// ---------- small read handlers ----------

fn result(status: i64, body: Value) -> Value {
    json!({"status": status, "body": body})
}

fn error_result(status: i64, message: &str) -> Value {
    let (err_type, code) = match status {
        404 => ("invalid_request_error", "model_not_found"),
        _ => ("invalid_request_error", "bad_request"),
    };
    result(
        status,
        json!({"error": {"message": message, "type": err_type, "code": code}}),
    )
}

fn disabled_view(state: &ReadsState) -> Value {
    let mut body = Map::new();
    for (key, raw) in state.kv_scope("disabledModels") {
        let value = serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw));
        body.insert(key, value);
    }
    result(200, Value::Object(body))
}

fn alias_view(state: &ReadsState) -> Value {
    let mut aliases = Map::new();
    for (key, raw) in state.kv_scope("modelAliases") {
        let value = if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
            serde_json::from_str::<String>(&raw).unwrap_or_else(|_| raw.clone())
        } else {
            raw
        };
        aliases.insert(key, Value::String(value));
    }
    result(200, json!({"aliases": aliases}))
}

fn custom_view(state: &ReadsState) -> Value {
    let mut models: Vec<Value> = state
        .kv_scope("customModels")
        .values()
        .map(|raw| {
            serde_json::from_str::<Value>(raw).unwrap_or_else(|_| Value::String(raw.clone()))
        })
        .collect();
    models.sort_by_key(canonical);
    result(200, json!({"models": models}))
}

fn deprecations_view(state: &ReadsState) -> Value {
    let provider = state.deprecations_provider.trim();
    let mut deps = Map::new();
    for (key, raw) in state.kv_scope("modelDeprecations") {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let text = |k: &str| obj.get(k).and_then(Value::as_str).unwrap_or_default();
        let (dep_provider, model) = (text("provider"), text("model"));
        if dep_provider.is_empty() || model.is_empty() {
            continue;
        }
        if !provider.is_empty() && dep_provider != provider {
            continue;
        }
        let mut dep = Map::new();
        dep.insert("provider".into(), json!(dep_provider));
        dep.insert("model".into(), json!(model));
        dep.insert("status".into(), json!(text("status")));
        for field in ["message", "successor", "detectedAt", "cooldownUntil"] {
            if !text(field).is_empty() {
                dep.insert(field.into(), json!(text(field)));
            }
        }
        deps.insert(key, Value::Object(dep));
    }
    result(200, json!({"provider": provider, "deprecations": deps}))
}

/// `modelhealth.ParseConfig` + `Marshal`: defaults, clamps.
fn health_config(settings: Option<&Value>) -> Value {
    let mut enabled = false;
    let mut interval_min: i64 = 60;
    let mut threshold: i64 = 3;
    let mut scope = "history".to_string();
    let mut auto_enable = false;
    if let Some(Value::Object(obj)) = settings
        .and_then(|s| s.as_object())
        .and_then(|s| s.get("modelHealth"))
    {
        if let Some(v) = obj.get("enabled").and_then(Value::as_bool) {
            enabled = v;
        }
        if let Some(v) = obj.get("intervalMin").and_then(Value::as_f64) {
            interval_min = v as i64;
        }
        if let Some(v) = obj.get("threshold").and_then(Value::as_f64) {
            threshold = v as i64;
        }
        if let Some(v) = obj.get("scope").and_then(Value::as_str) {
            scope = v.trim().to_string();
        }
        if let Some(v) = obj.get("autoEnable").and_then(Value::as_bool) {
            auto_enable = v;
        }
    }
    if interval_min <= 0 || interval_min > 1440 {
        interval_min = 60;
    }
    if threshold < 2 {
        threshold = 3;
    } else if threshold > 100 {
        threshold = 100;
    }
    if scope != "history" && scope != "failed" {
        scope = "history".to_string();
    }
    json!({
        "enabled": enabled,
        "intervalMin": interval_min,
        "threshold": threshold,
        "scope": scope,
        "autoEnable": auto_enable,
    })
}

fn health_view(state: &ReadsState) -> Value {
    let audit_raw = state
        .kv_scope("modelHealth.audit")
        .get("log")
        .cloned()
        .unwrap_or_default();
    let audit: Vec<Value> = serde_json::from_str::<Vec<Value>>(&audit_raw)
        .unwrap_or_default()
        .into_iter()
        .map(|entry| {
            let obj = entry.as_object().cloned().unwrap_or_default();
            let text = |k: &str| {
                obj.get(k)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            let mut out = Map::new();
            out.insert("provider".into(), json!(text("provider")));
            out.insert("model".into(), json!(text("model")));
            out.insert("action".into(), json!(text("action")));
            if !text("reason").is_empty() {
                out.insert("reason".into(), json!(text("reason")));
            }
            out.insert("actor".into(), json!(text("actor")));
            out.insert("at".into(), json!(text("at")));
            Value::Object(out)
        })
        .collect();
    let mut failures = Map::new();
    for (key, raw) in state.kv_scope("modelHealth.failures") {
        let parsed = serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null);
        let obj = parsed.as_object().cloned().unwrap_or_default();
        let mut count = int_value(obj.get("count")).unwrap_or(0);
        if count < 0 {
            count = 0;
        }
        let mut entry = Map::new();
        entry.insert("count".into(), json!(count));
        for field in ["lastError", "lastFailedAt", "resetAt"] {
            if let Some(v) = obj.get(field).and_then(Value::as_str)
                && !v.is_empty()
            {
                entry.insert(field.into(), json!(v));
            }
        }
        // json/v2 omitempty keeps false booleans.
        entry.insert(
            "disabledByScheduler".into(),
            json!(
                obj.get("disabledByScheduler")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            ),
        );
        entry.insert(
            "everProbed".into(),
            json!(
                obj.get("everProbed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            ),
        );
        failures.insert(key, Value::Object(entry));
    }
    result(
        200,
        json!({
            "config": health_config(state.settings.as_ref()),
            "audit": audit,
            "failures": failures,
        }),
    )
}

/// Capability flags the meta/caps enrichment resolves for one
/// provider/model: static catalog, big-pickle pattern, else
/// unknown (all false, no kind).
fn resolved_caps(provider: &str, model: &str) -> Option<&'static Caps> {
    if model == "big-pickle" {
        return Some(&BIG_PICKLE_CAPS);
    }
    if let Some(canonical) = canonical_provider(provider)
        && let Some(prefix) = lane_prefix(canonical)
        && let Some((_, c)) = catalog_for(prefix).iter().find(|(id, _)| *id == model)
    {
        return Some(c);
    }
    // The capability pattern table keys by model name, so a
    // model known under another lane still resolves its flags.
    for catalog in [OC_CATALOG, KC_CATALOG, DS_CATALOG] {
        if let Some((_, c)) = catalog.iter().find(|(id, _)| *id == model) {
            return Some(c);
        }
    }
    None
}

fn meta_view(state: &ReadsState) -> Value {
    // Latency aggregates: rows with total <= 0 skipped, means
    // integer-divided, ttft mean over positive ttft rows.
    #[derive(Default)]
    struct Agg {
        total: i64,
        count: i64,
        ttft: i64,
        ttft_count: i64,
    }
    let mut aggs: BTreeMap<(String, String), Agg> = BTreeMap::new();
    for (provider, model, ttft, total) in &state.latency {
        if *total <= 0 {
            continue;
        }
        let agg = aggs.entry((provider.clone(), model.clone())).or_default();
        agg.total += total;
        agg.count += 1;
        if *ttft > 0 {
            agg.ttft += ttft;
            agg.ttft_count += 1;
        }
    }
    let mut meta: BTreeMap<String, Value> = BTreeMap::new();
    let entry_for = |meta: &mut BTreeMap<String, Value>, provider: &str, model: &str| {
        meta.entry(format!("{provider}|{model}"))
            .or_insert_with(|| {
                json!({
                    "provider": provider, "model": model,
                    "ttftMs": 0, "totalMs": 0, "samples": 0,
                    "contextWindow": 0, "kind": "",
                    "vision": false, "reasoning": false, "audioInput": false,
                })
            })
            .clone()
    };
    for ((provider, model), agg) in &aggs {
        let mut entry = entry_for(&mut meta, provider, model);
        entry["ttftMs"] = json!(if agg.ttft_count > 0 {
            agg.ttft / agg.ttft_count
        } else {
            0
        });
        entry["totalMs"] = json!(agg.total / agg.count);
        entry["samples"] = json!(agg.count);
        meta.insert(format!("{provider}|{model}"), entry);
    }
    for cm in custom_models(state) {
        let mut entry = entry_for(&mut meta, &cm.provider_alias, &cm.id);
        if cm.context_window > 0 {
            entry["contextWindow"] = json!(cm.context_window);
        }
        let kind = go_lower(cm.model_type.trim());
        if !kind.is_empty() {
            entry["kind"] = json!(kind);
        }
        if cm.caps.get("vision") == Some(&true) {
            entry["vision"] = json!(true);
        }
        if cm.caps.get("reasoning") == Some(&true) {
            entry["reasoning"] = json!(true);
        }
        if cm.caps.get("audio") == Some(&true) || cm.caps.get("audioInput") == Some(&true) {
            entry["audioInput"] = json!(true);
        }
        meta.insert(format!("{}|{}", cm.provider_alias, cm.id), entry);
    }
    // Registry enrichment: kind for static models, caps OR-ed.
    for entry in meta.values_mut() {
        let provider = entry["provider"].as_str().unwrap_or_default().to_string();
        let model = entry["model"].as_str().unwrap_or_default().to_string();
        // GetProviderModelKind: only jev-1.13-free declares a
        // kind (systemone) among the lane catalogs.
        if entry["kind"].as_str() == Some("")
            && canonical_provider(&provider) == Some("opencode")
            && model == "jev-1.13-free"
        {
            entry["kind"] = json!("systemone");
        }
        if let Some(c) = resolved_caps(&provider, &model) {
            if c.vision {
                entry["vision"] = json!(true);
            }
            if c.reasoning {
                entry["reasoning"] = json!(true);
            }
        }
    }
    let meta_obj: Map<String, Value> = meta.into_iter().collect();
    result(200, json!({"meta": meta_obj}))
}

fn caps_view(state: &ReadsState) -> Value {
    let provider = state
        .caps_provider
        .clone()
        .unwrap_or_else(|| "opencode".into());
    if provider.is_empty() {
        return error_result(400, "provider is required");
    }
    let Some(canonical) = canonical_provider(&provider) else {
        if provider.starts_with("openai-compatible") || provider.starts_with("anthropic-compatible")
        {
            return result(200, json!({"provider": provider, "caps": {}}));
        }
        return error_result(404, "unknown provider or no static models");
    };
    let (_prefix, catalog) = match lane_prefix(canonical) {
        Some(prefix) => (prefix, catalog_for(prefix)),
        None if canonical == "deepseek" => ("ds", DS_CATALOG),
        None => {
            // Known registry provider outside the recorded set.
            return error_result(404, "unknown provider or no static models");
        }
    };
    let mut caps: Map<String, Value> = catalog
        .iter()
        .map(|(id, c)| ((*id).to_string(), caps_value(c)))
        .collect();
    // Custom rows for this provider, merged additively.
    for cm in custom_models(state) {
        if !is_llm_custom(&cm.model_type) {
            continue;
        }
        if cm.provider_alias != provider && cm.provider_alias != canonical {
            continue;
        }
        let base = resolved_caps(&cm.provider_alias, &cm.id);
        let mut entry = base.map_or_else(
            || {
                json!({
                    "vision": false, "search": false, "reasoning": false,
                    "jailbreak": false, "contextWindow": 0, "maxOutput": 0,
                    "thinkingLevels": [], "free": false,
                })
            },
            caps_value,
        );
        // Declared limits publish through the capability
        // registry before resolution; undeclared limits fall
        // to the 128k/4096 floor of the detail resolver.
        if entry["contextWindow"].as_i64() == Some(0) {
            entry["contextWindow"] = json!(if cm.context_window > 0 {
                cm.context_window
            } else {
                128_000
            });
        }
        if entry["maxOutput"].as_i64() == Some(0) {
            entry["maxOutput"] = json!(if cm.max_output > 0 {
                cm.max_output
            } else {
                4_096
            });
        }
        for (flag, field) in [
            ("vision", "vision"),
            ("search", "search"),
            ("reasoning", "reasoning"),
            ("jailbreak", "jailbreak"),
            ("uncensored", "jailbreak"),
            ("unrestricted", "jailbreak"),
            ("free", "free"),
        ] {
            if cm.caps.get(flag) == Some(&true) {
                entry[field] = json!(true);
            }
        }
        if cm.id.ends_with("-free") || cm.id == "big-pickle" {
            entry["free"] = json!(true);
        }
        if entry["reasoning"].as_bool() == Some(true)
            && entry["thinkingLevels"]
                .as_array()
                .is_some_and(|l| l.is_empty())
        {
            entry["thinkingLevels"] = json!(["none", "low", "medium", "high"]);
        }
        match caps.get(&cm.id) {
            None => {
                caps.insert(cm.id.clone(), entry);
            }
            Some(existing) => {
                let mut merged = existing.clone();
                for field in ["vision", "search", "reasoning", "jailbreak", "free"] {
                    if entry[field].as_bool() == Some(true) {
                        merged[field] = json!(true);
                    }
                }
                let levels = entry["thinkingLevels"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if !levels.is_empty() {
                    merged["thinkingLevels"] = Value::Array(levels);
                }
                caps.insert(cm.id.clone(), merged);
            }
        }
    }
    result(200, json!({"provider": canonical, "caps": caps}))
}

// ---------- listing builder (inventory / routable / models) ----------

struct LaneGroup {
    prefix: &'static str,
    canonical: &'static str,
    label: &'static str,
    connected: bool,
    active: bool,
    /// Pinned enabledModels of the representative connection.
    pinned: Vec<String>,
}

fn enabled_models(data: &Value) -> Vec<String> {
    let Some(obj) = data.as_object() else {
        return Vec::new();
    };
    let from = |value: Option<&Value>| -> Vec<String> {
        value
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| i.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let nested = obj
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .and_then(|psd| psd.get("enabledModels"));
    let pinned = from(nested);
    if !pinned.is_empty() {
        return pinned;
    }
    from(obj.get("enabledModels"))
}

fn lane_group(state: &ReadsState, canonical: &'static str) -> LaneGroup {
    let prefix = lane_prefix(canonical).unwrap_or_default();
    let mut connected = false;
    let mut active = false;
    let mut pinned = Vec::new();
    for conn in &state.connections {
        if canonical_provider(&conn.provider) != Some(canonical) {
            continue;
        }
        connected = true;
        if conn.is_active != 0 {
            if !active {
                pinned = enabled_models(&conn.data);
            }
            active = true;
        }
    }
    LaneGroup {
        prefix,
        canonical,
        label: if canonical == "opencode" {
            "OpenCode Free"
        } else {
            "Kilo Code"
        },
        connected,
        active,
        pinned,
    }
}

fn strip_lane_prefix<'a>(id: &'a str, group: &LaneGroup) -> &'a str {
    for spelling in [group.prefix, group.canonical] {
        if let Some(stripped) = id.strip_prefix(&format!("{spelling}/")) {
            return stripped;
        }
    }
    id
}

fn group_customs(state: &ReadsState, group: &LaneGroup) -> Vec<CustomModel> {
    custom_models(state)
        .into_iter()
        .filter(|cm| cm.provider_alias == group.prefix || cm.provider_alias == group.canonical)
        .collect()
}

fn inventory_view(state: &ReadsState) -> Value {
    let index = disabled_index(state);
    let mut providers: Vec<Value> = Vec::new();
    let combos: Vec<&Combo> = state.combos.iter().filter(|c| !c.name.is_empty()).collect();
    if !combos.is_empty() {
        let mut models: Vec<Value> = combos
            .iter()
            .map(|combo| {
                json!({
                    "id": combo.name,
                    "custom": false,
                    "disabled": model_disabled(&index, "combos", &combo.name),
                })
            })
            .collect();
        models.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        providers.push(json!({
            "provider": "combos", "id": "combos", "kind": "combos",
            "label": "Combos", "connected": true, "active": true,
            "models": models,
        }));
    }
    let mut groups = Vec::new();
    for canonical in ["opencode", "kilocode"] {
        let group = lane_group(state, canonical);
        let customs = group_customs(state, &group);
        // opencode is a no-auth group: always present. kilocode
        // appears with a connection or custom rows.
        if canonical == "kilocode" && !group.connected && customs.is_empty() {
            continue;
        }
        // Entries keyed by bare id: catalog/pinned, customs,
        // then disabled ids that must stay visible.
        let mut entries: BTreeMap<String, (String, bool)> = BTreeMap::new();
        let add =
            |entries: &mut BTreeMap<String, (String, bool)>, id: &str, name: &str, custom: bool| {
                let id = id.trim();
                if id.is_empty() {
                    return;
                }
                let entry = entries
                    .entry(id.to_string())
                    .or_insert_with(|| (name.to_string(), custom));
                if entry.0.is_empty() {
                    entry.0 = name.to_string();
                }
                entry.1 = entry.1 || custom;
            };
        let pinned: BTreeSet<String> = group
            .pinned
            .iter()
            .map(|id| strip_lane_prefix(id.trim(), &group).to_string())
            .filter(|id| !id.is_empty())
            .collect();
        if !pinned.is_empty() {
            for id in &pinned {
                add(&mut entries, id, "", false);
            }
            for cm in &customs {
                if is_llm_custom(&cm.model_type)
                    && (pinned.contains(&cm.id)
                        || pinned.contains(strip_lane_prefix(&cm.id, &group)))
                {
                    add(&mut entries, &cm.id, &cm.name, true);
                }
            }
        } else {
            for (id, _) in catalog_for(group.prefix) {
                add(&mut entries, id, "", false);
            }
            for cm in &customs {
                if is_llm_custom(&cm.model_type) {
                    add(&mut entries, &cm.id, &cm.name, true);
                }
            }
        }
        for bucket in [group.prefix, group.canonical] {
            if let Some(set) = index.get(bucket) {
                for id in set {
                    add(&mut entries, id, "", false);
                }
            }
        }
        let models: Vec<Value> = entries
            .into_iter()
            .map(|(id, (name, custom))| {
                let disabled = model_disabled(&index, group.prefix, &id)
                    || model_disabled(&index, group.canonical, &id);
                let mut entry = Map::new();
                entry.insert("id".into(), json!(id));
                if !name.is_empty() {
                    entry.insert("name".into(), json!(name));
                }
                entry.insert("custom".into(), json!(custom));
                entry.insert("disabled".into(), json!(disabled));
                Value::Object(entry)
            })
            .collect();
        if !group.connected && models.is_empty() {
            continue;
        }
        groups.push(json!({
            "provider": group.prefix,
            "id": group.canonical,
            "label": group.label,
            "connected": group.connected,
            "active": group.active,
            "models": models,
        }));
    }
    // Combos first, then active, connected, label (Go sort).
    groups.sort_by(|a, b| {
        let key = |g: &Value| {
            (
                !g["active"].as_bool().unwrap_or(false),
                !g["connected"].as_bool().unwrap_or(false),
                go_lower(g["label"].as_str().unwrap_or_default()),
            )
        };
        key(a).cmp(&key(b))
    });
    providers.extend(groups);
    result(200, json!({"providers": providers}))
}

/// One published listing entry before shaping.
struct Published {
    id: String,
    owned_by: String,
    context_length: Option<i64>,
    max_completion_tokens: Option<i64>,
    thinking_levels: Vec<String>,
}

fn model_limits(
    state: &ReadsState,
    prefix: &str,
    bare_id: &str,
    lane_active: bool,
) -> (i64, i64, Vec<String>) {
    if let Some((_, c)) = catalog_for(prefix).iter().find(|(id, _)| *id == bare_id) {
        return (
            c.context_window,
            c.max_output,
            c.thinking_levels.iter().map(|s| (*s).to_string()).collect(),
        );
    }
    if bare_id == "big-pickle" {
        return (
            BIG_PICKLE_CAPS.context_window,
            BIG_PICKLE_CAPS.max_output,
            BIG_PICKLE_CAPS
                .thinking_levels
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        );
    }
    for cm in custom_models(state) {
        if cm.id == bare_id
            && (cm.provider_alias == prefix
                || canonical_provider(&cm.provider_alias) == canonical_provider(prefix))
        {
            // Declared reasoning surfaces as thinking levels
            // except on the connected-provider path when the
            // custom row's alias is the short prefix spelling.
            let levels = if cm.caps.get("reasoning") == Some(&true)
                && (!lane_active || Some(cm.provider_alias.as_str()) == canonical_provider(prefix))
            {
                vec!["none".into(), "low".into(), "medium".into(), "high".into()]
            } else {
                Vec::new()
            };
            return (
                if cm.context_window > 0 {
                    cm.context_window
                } else {
                    128_000
                },
                if cm.max_output > 0 {
                    cm.max_output
                } else {
                    4_096
                },
                levels,
            );
        }
    }
    (128_000, 4_096, Vec::new())
}

fn combo_limits(state: &ReadsState, combo: &Combo, depth: usize) -> Option<(i64, i64)> {
    if combo.models.is_empty() || depth > 8 {
        return None;
    }
    let mut limits: Option<(i64, i64)> = None;
    for member in &combo.models {
        let seat = if let Some(nested) = state.combos.iter().find(|c| &c.name == member) {
            combo_limits(state, nested, depth + 1)
        } else if let Some((prefix, bare)) = member.split_once('/') {
            match canonical_provider(prefix).and_then(lane_prefix) {
                Some(lane) => {
                    let (ctx, max, _) = model_limits(state, lane, bare, false);
                    Some((ctx, max))
                }
                None => Some((128_000, 4_096)),
            }
        } else {
            Some((128_000, 4_096))
        };
        if let Some((ctx, max)) = seat {
            limits = Some(match limits {
                None => (ctx, max),
                Some((c, m)) => (c.min(ctx), m.min(max)),
            });
        }
    }
    limits
}

/// The filtered lane listing shared by routable (connected
/// mode) and /api/models (all mode).
fn published_listing(state: &ReadsState, connected_mode: bool) -> Vec<Published> {
    let index = disabled_index(state);
    let mut out: Vec<Published> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut push = |out: &mut Vec<Published>, entry: Published| {
        if seen.insert(entry.id.clone()) {
            out.push(entry);
        }
    };
    for combo in &state.combos {
        if combo.name.is_empty() || model_disabled(&index, "combos", &combo.name) {
            continue;
        }
        let limits = combo_limits(state, combo, 0);
        push(
            &mut out,
            Published {
                id: combo.name.clone(),
                owned_by: "combo".into(),
                context_length: limits.map(|l| l.0),
                max_completion_tokens: limits.map(|l| l.1),
                thinking_levels: Vec::new(),
            },
        );
    }
    let any_active = state.connections.iter().any(|c| c.is_active != 0);
    let aliases = alias_targets(state);
    for canonical in ["opencode", "kilocode"] {
        let group = lane_group(state, canonical);
        // Lane inclusion: opencode always (no-auth). kilocode
        // with an active connection, or in the all-mode catalog
        // dump when nothing is active. Connected mode with
        // rows-but-none-active narrows to no-auth only.
        let include = canonical == "opencode"
            || group.active
            || (!connected_mode && !any_active && state.connections.is_empty());
        if !include {
            continue;
        }
        // Customs publish under both spellings when the group
        // comes from an active connection; an appended noAuth
        // catalog group only carries prefix-spelling customs.
        let customs: Vec<CustomModel> = custom_models(state)
            .into_iter()
            .filter(|cm| {
                cm.provider_alias == group.prefix
                    || (group.active && cm.provider_alias == group.canonical)
            })
            .collect();
        let pinned: Vec<String> = group
            .pinned
            .iter()
            .map(|id| strip_lane_prefix(id.trim(), &group).to_string())
            .filter(|id| !id.is_empty())
            .collect();
        // (bare id, alias-only) — alias-published entries carry
        // no thinking levels.
        let mut bare_ids: Vec<(String, bool)> = Vec::new();
        if !pinned.is_empty() && group.active {
            bare_ids.extend(pinned.into_iter().map(|id| (id, false)));
        } else {
            bare_ids.extend(
                catalog_for(group.prefix)
                    .iter()
                    .map(|(id, _)| ((*id).to_string(), false)),
            );
            for cm in &customs {
                if is_llm_custom(&cm.model_type) {
                    bare_ids.push((cm.id.clone(), false));
                }
            }
            // Alias targets naming this lane publish their model
            // when the lane is connected, or in the no-connection
            // catalog dump; an inactive row suppresses them.
            if any_active || state.connections.is_empty() {
                for target in aliases.values() {
                    if let Some((prefix, bare)) = target.split_once('/')
                        && canonical_provider(prefix) == Some(canonical)
                    {
                        bare_ids.push((bare.to_string(), true));
                    }
                }
            }
        }
        for (bare, alias_only) in bare_ids {
            if model_disabled(&index, group.prefix, &bare) {
                continue;
            }
            let (ctx, max, levels) = model_limits(state, group.prefix, &bare, group.active);
            let _ = alias_only;
            push(
                &mut out,
                Published {
                    id: format!("{}/{bare}", group.prefix),
                    owned_by: group.prefix.into(),
                    context_length: Some(ctx),
                    max_completion_tokens: Some(max),
                    thinking_levels: levels,
                },
            );
        }
    }
    out
}

fn alias_targets(state: &ReadsState) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (name, raw) in state.kv_scope("modelAliases") {
        let target = if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
            serde_json::from_str::<String>(&raw).unwrap_or_else(|_| raw.clone())
        } else {
            raw
        };
        if !name.is_empty() && !target.is_empty() {
            out.insert(name, target);
        }
    }
    out
}

fn routable_view(state: &ReadsState) -> Value {
    let models: Vec<Value> = published_listing(state, true)
        .into_iter()
        .map(|entry| json!(entry.id))
        .collect();
    result(200, json!({"models": models}))
}

fn models_list_view(state: &ReadsState) -> Value {
    let mut seen_providers = BTreeSet::new();
    for conn in &state.connections {
        if conn.provider.is_empty() || conn.is_active == 0 {
            continue;
        }
        let canonical = canonical_provider(&conn.provider)
            .map(str::to_string)
            .unwrap_or_else(|| conn.provider.clone());
        seen_providers.insert(canonical);
    }
    let data: Vec<Value> = published_listing(state, false)
        .into_iter()
        .map(|entry| {
            let mut obj = Map::new();
            obj.insert("id".into(), json!(entry.id));
            obj.insert("object".into(), json!("model"));
            obj.insert("owned_by".into(), json!(entry.owned_by));
            if let Some(ctx) = entry.context_length {
                obj.insert("context_length".into(), json!(ctx));
            }
            if let Some(max) = entry.max_completion_tokens {
                obj.insert("max_completion_tokens".into(), json!(max));
            }
            if !entry.thinking_levels.is_empty() {
                obj.insert("thinking_levels".into(), json!(entry.thinking_levels));
            }
            Value::Object(obj)
        })
        .collect();
    result(
        200,
        json!({
            "object": "list",
            "mode": "all",
            "connections": seen_providers.len(),
            "data": data,
        }),
    )
}

// ---------- route-check ----------

fn provider_can_serve(state: &ReadsState, canonical: &str) -> bool {
    if canonical == "opencode" {
        return true;
    }
    state
        .connections
        .iter()
        .any(|conn| conn.is_active != 0 && canonical_provider(&conn.provider) == Some(canonical))
}

/// Resolve one id to (provider, is_combo_members).
fn resolve_route(
    state: &ReadsState,
    id: &str,
    depth: usize,
) -> Option<(String, Option<Vec<String>>)> {
    if depth > 8 {
        return None;
    }
    if let Some(combo) = state
        .combos
        .iter()
        .find(|c| c.name == id && !c.models.is_empty())
    {
        return Some((String::new(), Some(combo.models.clone())));
    }
    if let Some(target) = alias_targets(state).get(id) {
        return resolve_route(state, target, depth + 1);
    }
    let Some((prefix, _model)) = id.split_once('/') else {
        // Bare ids resolve to a passthrough provider with an
        // active connection (deepseek in the recorded set).
        if state.connections.iter().any(|conn| {
            conn.is_active != 0 && canonical_provider(&conn.provider) == Some("deepseek")
        }) {
            return Some(("deepseek".to_string(), None));
        }
        return None;
    };
    if prefix.is_empty() {
        return None;
    }
    let provider = canonical_provider(prefix)
        .map(str::to_string)
        .unwrap_or_else(|| prefix.to_string());
    Some((provider, None))
}

fn route_check_view(state: &ReadsState) -> Value {
    let id = state.route_id.clone().unwrap_or_default();
    let id = id.trim();
    if id.is_empty() {
        return error_result(400, "missing id query parameter");
    }
    let Some((provider, members)) = resolve_route(state, id, 0) else {
        return result(200, json!({"routable": false, "reason": "unresolved"}));
    };
    if let Some(members) = members {
        let mut first_provider = String::new();
        for member in &members {
            if let Some((member_provider, nested)) = resolve_route(state, member, 1) {
                if nested.is_some() {
                    // Nested combo: judge by its own members.
                    let nested_state = route_check_members(state, &nested.unwrap_or_default());
                    if let Some(p) = nested_state {
                        return result(200, json!({"routable": true, "provider": p}));
                    }
                    continue;
                }
                if first_provider.is_empty() {
                    first_provider = member_provider.clone();
                }
                if provider_can_serve(state, &member_provider) {
                    return result(200, json!({"routable": true, "provider": member_provider}));
                }
            }
        }
        if first_provider.is_empty() {
            return result(200, json!({"routable": false, "reason": "unresolved"}));
        }
        return result(
            200,
            json!({
                "routable": false,
                "provider": first_provider,
                "reason": "no_active_connection",
            }),
        );
    }
    if provider_can_serve(state, &provider) {
        return result(200, json!({"routable": true, "provider": provider}));
    }
    if canonical_provider(&provider).is_some() {
        return result(
            200,
            json!({
                "routable": false,
                "provider": provider,
                "reason": "no_active_connection",
            }),
        );
    }
    result(
        200,
        json!({
            "routable": false,
            "provider": provider,
            "reason": "unresolved",
        }),
    )
}

fn route_check_members(state: &ReadsState, members: &[String]) -> Option<String> {
    for member in members {
        if let Some((provider, nested)) = resolve_route(state, member, 1) {
            if let Some(nested) = nested {
                if let Some(p) = route_check_members(state, &nested) {
                    return Some(p);
                }
            } else if provider_can_serve(state, &provider) {
                return Some(provider);
            }
        }
    }
    None
}

// ---------- model breakers ----------

/// Port of `ModelsBreakersJSON`: drive the breaker state
/// machine (threshold 5, disable after 3 cycles) per pair in
/// first-seen order, then rank disabled < cooling < closed.
pub fn models_breakers_json(state: String) -> Result<String, String> {
    let Some(map) = parse_state(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    #[derive(Default)]
    struct Breaker {
        provider: String,
        model: String,
        failures: i64,
        cooldowns: i64,
        since: i64,
        disabled: bool,
        cooling: bool,
    }
    let mut order: Vec<(String, String)> = Vec::new();
    let mut breakers: BTreeMap<(String, String), Breaker> = BTreeMap::new();
    if let Some(pairs) = map.get("pairs")
        && !pairs.is_null()
    {
        let Some(pairs) = pairs.as_array() else {
            return Ok(BAD_STATE.to_string());
        };
        for pair in pairs {
            if pair.is_null() {
                continue;
            }
            let Some(obj) = pair.as_object() else {
                return Ok(BAD_STATE.to_string());
            };
            let text = |k: &str| match obj.get(k) {
                None | Some(Value::Null) => Some(String::new()),
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => None,
            };
            let (Some(provider), Some(model)) = (text("provider"), text("model")) else {
                return Ok(BAD_STATE.to_string());
            };
            let Some(failures) = int_value(obj.get("failures")) else {
                return Ok(BAD_STATE.to_string());
            };
            let success = match obj.get("success") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Ok(BAD_STATE.to_string()),
            };
            // Registry keys lowercase both halves (per-rune,
            // like Go strings.ToLower) and status rows split
            // the key at its first slash.
            let joined = format!("{}/{}", go_lower(&provider), go_lower(&model));
            let (provider, model) = match joined.split_once('/') {
                Some((provider, model)) => (provider.to_string(), model.to_string()),
                None => (joined, String::new()),
            };
            let key = (provider.clone(), model.clone());
            if !breakers.contains_key(&key) {
                order.push(key.clone());
                breakers.insert(
                    key.clone(),
                    Breaker {
                        provider,
                        model,
                        ..Breaker::default()
                    },
                );
            }
            let breaker = breakers.get_mut(&key).expect("inserted");
            for _ in 0..failures.max(0) {
                if breaker.disabled {
                    break;
                }
                breaker.failures += 1;
                if breaker.failures < breaker.since + 5 {
                    continue;
                }
                breaker.cooldowns += 1;
                if breaker.cooldowns >= 3 {
                    breaker.disabled = true;
                    breaker.cooling = false;
                } else {
                    breaker.cooling = true;
                    breaker.since = breaker.failures;
                }
            }
            if success && !breaker.disabled {
                breaker.failures = 0;
                breaker.cooldowns = 0;
                breaker.since = 0;
                breaker.cooling = false;
            }
        }
    }
    let mut models: Vec<Value> = order
        .iter()
        .map(|key| {
            let b = &breakers[key];
            let (state_name, retry) = if b.disabled {
                ("disabled", 0)
            } else if b.cooling {
                ("cooling", 1)
            } else {
                ("closed", 0)
            };
            json!({
                "provider": b.provider,
                "model": b.model,
                "state": state_name,
                "failures": b.failures,
                "cooldowns": b.cooldowns,
                "retryAfterMs": retry,
            })
        })
        .collect();
    let rank = |m: &Value| match m["state"].as_str() {
        Some("disabled") => 0,
        Some("cooling") => 1,
        _ => 2,
    };
    models.sort_by(|a, b| {
        (rank(a), a["provider"].as_str(), a["model"].as_str()).cmp(&(
            rank(b),
            b["provider"].as_str(),
            b["model"].as_str(),
        ))
    });
    Ok(canonical(&result(200, json!({"models": models}))))
}

// ---------- console logs ----------

fn parse_level(raw: &str) -> Option<&'static str> {
    match go_lower(raw.trim()).as_str() {
        "debug" => Some("debug"),
        "info" => Some("info"),
        "warn" => Some("warn"),
        "error" => Some("error"),
        _ => None,
    }
}

/// Port of `ModelsConsoleJSON`: buffered entries with the
/// logger's rendered line, level read, SSE init frame, tail
/// lines and level parsing.
pub fn models_console_json(state: String) -> Result<String, String> {
    let Some(map) = parse_state(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    let text_field = |key: &str| match map.get(key) {
        None | Some(Value::Null) => Some(String::new()),
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => None,
    };
    let (Some(level_raw), Some(parse_raw)) = (text_field("level"), text_field("parseLevel")) else {
        return Ok(BAD_STATE.to_string());
    };
    let Some(tail_limit) = int_value(map.get("tailLimit")) else {
        return Ok(BAD_STATE.to_string());
    };
    let mut entries: Vec<Value> = Vec::new();
    if let Some(lines) = map.get("lines")
        && !lines.is_null()
    {
        let Some(lines) = lines.as_array() else {
            return Ok(BAD_STATE.to_string());
        };
        for line in lines {
            if line.is_null() {
                continue;
            }
            let Some(obj) = line.as_object() else {
                return Ok(BAD_STATE.to_string());
            };
            let field = |k: &str| match obj.get(k) {
                None | Some(Value::Null) => Some(String::new()),
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => None,
            };
            let (Some(level), Some(msg)) = (field("level"), field("msg")) else {
                return Ok(BAD_STATE.to_string());
            };
            let (level_name, prefix) = match level.as_str() {
                "debug" => ("debug", "DBG"),
                "warn" => ("warn", "WRN"),
                "error" => ("error", "ERR"),
                _ => ("info", "INF"),
            };
            entries.push(json!({
                "time": "<time>",
                "level": level_name,
                "line": format!("{prefix} [record] {msg}"),
            }));
        }
    }
    // Buffer cap: consoleMaxLines = 200, newest kept.
    if entries.len() > 200 {
        entries.drain(..entries.len() - 200);
    }
    let level = parse_level(&level_raw).unwrap_or("debug");
    // Wrapper emits at debug, then applies the state level when
    // it parses; an unparseable level leaves debug in place.
    let stream = if entries.is_empty() {
        String::new()
    } else {
        format!(
            "data: {}\n\n",
            canonical(&json!({"type": "init", "entries": entries}))
        )
    };
    let mut tail_lines: Vec<String> = Vec::new();
    if let Some(lines) = map.get("tailLines") {
        let Some(lines) = string_list(Some(lines)) else {
            return Ok(BAD_STATE.to_string());
        };
        tail_lines = lines;
    }
    // TailFileLines skips empty lines; the missing-file
    // form (negative limit) errors, except i64::MIN whose
    // negation overflows back to a non-positive limit.
    let tail_lines: Vec<String> = tail_lines
        .into_iter()
        .filter(|line| !line.is_empty())
        .collect();
    let (tail, tail_error) = if tail_limit < 0 && tail_limit != i64::MIN {
        (Vec::new(), true)
    } else if tail_limit <= 0 {
        (Vec::new(), false)
    } else {
        let limit = tail_limit as usize;
        let start = tail_lines.len().saturating_sub(limit);
        (tail_lines[start..].to_vec(), false)
    };
    let (parsed, parse_ok) = match parse_level(&parse_raw) {
        Some(name) => (name, true),
        None => ("debug", false),
    };
    Ok(canonical(&json!({
        "get": result(200, json!({"success": true, "logs": entries})),
        "level": result(200, json!({"success": true, "level": level})),
        "stream": stream,
        "tail": tail,
        "tailError": tail_error,
        "parseLevel": parsed,
        "parseOK": parse_ok,
        "levelString": level,
    })))
}

// ---------- entry ----------

/// Port of `ModelsReadsJSON`: the models/misc dashboard reads
/// over one seeded state.
pub fn models_reads_json(state: String) -> Result<String, String> {
    let Some(parsed) = parse_reads_state(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    Ok(canonical(&json!({
        "disabled": disabled_view(&parsed),
        "alias": alias_view(&parsed),
        "custom": custom_view(&parsed),
        "deprecations": deprecations_view(&parsed),
        "health": health_view(&parsed),
        "meta": meta_view(&parsed),
        "caps": caps_view(&parsed),
        "routeCheck": route_check_view(&parsed),
        "inventory": inventory_view(&parsed),
        "routable": routable_view(&parsed),
        "models": models_list_view(&parsed),
    })))
}
