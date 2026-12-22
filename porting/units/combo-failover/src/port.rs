//! Rust port of the combo-failover recording wrappers: mirrors of
//! the Go wrappers' injection over the native
//! `router_server::failover` cores (path dependency, so diff
//! replays the landed code, not a second implementation).

#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use router_core::config_store::{Combo, SecurityConfig};
use router_providers::zen_catalog::{Compatibility, ModelDef};
use router_server::failover;
use serde::Deserialize;
use serde_json::{Value as Json, json};

fn sort_keys(value: &Json) -> Json {
    match value {
        Json::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            Json::Object(
                entries
                    .into_iter()
                    .map(|(k, v)| (k.clone(), sort_keys(v)))
                    .collect(),
            )
        }
        Json::Array(items) => Json::Array(items.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

fn out(value: Json) -> Result<String, String> {
    // Go json.Marshal of a map: sorted keys + HTML escaping.
    let text = serde_json::to_string(&sort_keys(&value)).map_err(|e| e.to_string())?;
    Ok(text
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026"))
}

fn bad_state() -> Result<String, String> {
    out(json!({"error": "bad state"}))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ModelIn {
    id: String,
    #[allow(dead_code)]
    name: String,
    source: String,
    reasoning: bool,
    context_window: i64,
    max_tokens: i64,
    input: Vec<String>,
    compat: CompatIn,
    #[allow(dead_code)]
    cost: CostIn,
    #[allow(dead_code)]
    wire_api: String,
    paid: bool,
    supports_tools: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct CompatIn {
    supports_reasoning_effort: bool,
    supports_developer_role: bool,
    #[allow(dead_code)]
    thinking_format: String,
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
            input: m.input,
            compat: Compatibility {
                supports_reasoning_effort: m.compat.supports_reasoning_effort,
                supports_developer_role: m.compat.supports_developer_role,
                thinking_format: m.compat.thinking_format,
            },
            supports_tools: m.supports_tools,
            paid: m.paid,
            ..ModelDef::default()
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CostIn {
    #[allow(dead_code)]
    input: i64,
    #[allow(dead_code)]
    output: i64,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SecurityIn {
    mode: String,
    allowed_upstreams: Vec<String>,
    allow_cross_provider_failover: bool,
    unsafe_allow_non_loopback_bind: bool,
    dlp: String,
}

impl From<SecurityIn> for SecurityConfig {
    fn from(s: SecurityIn) -> Self {
        SecurityConfig {
            mode: s.mode,
            allowed_upstreams: s.allowed_upstreams,
            allow_cross_provider_failover: s.allow_cross_provider_failover,
            unsafe_allow_non_loopback_bind: s.unsafe_allow_non_loopback_bind,
            dlp: s.dlp,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ComboIn {
    name: String,
    models: Vec<String>,
}

fn parse<T: serde::de::DeserializeOwned>(state: &str) -> Option<T> {
    // Go encoding/json: null into a scalar/slice/struct field is a
    // no-op leaving the zero value; serde rejects it. Strip null
    // object members (recursively) before decoding to mirror that.
    // Null array elements become ""/0/false by position type in Go
    // only for string slices (zero ""), handled by callers' types
    // via the same strip when elements are objects.
    fn strip(value: &mut Json) {
        match value {
            Json::Object(map) => {
                map.retain(|_, v| !v.is_null());
                for v in map.values_mut() {
                    strip(v);
                }
            }
            Json::Array(items) => {
                for item in items {
                    if item.is_null() {
                        *item = Json::String(String::new());
                    } else {
                        strip(item);
                    }
                }
            }
            _ => {}
        }
    }
    let mut value: Json = serde_json::from_str(state).ok()?;
    strip(&mut value);
    serde_json::from_value(value).ok()
}

/// Port of `FailFindComboJSON`.
pub fn fail_find_combo_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct In {
        combos: Vec<ComboIn>,
        requested: String,
        catalog: Vec<ModelIn>,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    let combos: Vec<Combo> = input
        .combos
        .into_iter()
        .map(|c| Combo {
            name: c.name,
            models: c.models,
        })
        .collect();
    let catalog: Vec<ModelDef> = input.catalog.into_iter().map(ModelDef::from).collect();
    let Some(combo) = failover::find_combo(&combos, &input.requested, |id| {
        failover::resolve_model(&catalog, id).is_some()
    }) else {
        if let Some(model) = failover::resolve_model(&catalog, &input.requested) {
            return out(json!({"found": null, "queue": [model.id], "error": ""}));
        }
        return out(json!({"found": null, "queue": [],
            "error": format!("unknown model: {}", input.requested)}));
    };
    match failover::combo_queue(combo, &catalog) {
        Ok(queue) => out(json!({
            "found": combo.name,
            "queue": queue.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
            "error": "",
        })),
        Err(message) => out(json!({"found": combo.name, "queue": [], "error": message})),
    }
}

/// Port of `FailSelectJSON`.
pub fn fail_select_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct In {
        current: ModelIn,
        catalog: Vec<ModelIn>,
        tried: Vec<String>,
        cooling: Vec<String>,
        security: SecurityIn,
        allowed: bool,
        queue: Vec<ModelIn>,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    let current = ModelDef::from(input.current);
    let catalog: Vec<ModelDef> = input.catalog.into_iter().map(ModelDef::from).collect();
    let queue: Vec<ModelDef> = input.queue.into_iter().map(ModelDef::from).collect();
    let security = SecurityConfig::from(input.security);
    let tried: BTreeSet<String> = input.tried.into_iter().collect();
    let cooling: BTreeSet<String> = input.cooling.into_iter().collect();
    match failover::select_failover(
        &current,
        &catalog,
        &tried,
        &security,
        input.allowed,
        &queue,
        &cooling,
    ) {
        Some(next) => out(json!({"next": next.id})),
        None => out(json!({"next": null})),
    }
}

/// Port of `FailRetryJSON`.
pub fn fail_retry_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct In {
        allowed: bool,
        status: i64,
        x_should_retry: String,
        retry_after: String,
        retry_after_ms: String,
        retry: i64,
        waited_ms: i64,
        max_timeout_seconds: i64,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    if input.retry < 0
        && input.allowed
        && (input.status == 429 || input.status >= 500)
        && input.x_should_retry != "false"
        && router_providers::zen_executor::retry_after_ms(
            &input.retry_after,
            &input.retry_after_ms,
            "",
        )
        .is_none()
    {
        return Err("runtime error: negative shift amount".to_string());
    }
    let x_should_retry =
        (!input.x_should_retry.is_empty()).then_some(input.x_should_retry.as_str());
    match failover::retry_decision(
        input.allowed,
        input.status,
        x_should_retry,
        &input.retry_after,
        &input.retry_after_ms,
        input.retry,
        input.waited_ms,
        input.max_timeout_seconds,
    ) {
        Some((retry_ms, wait_ms)) => {
            out(json!({"retry": true, "retryMs": retry_ms, "waitMs": wait_ms}))
        }
        None => out(json!({"retry": false})),
    }
}

/// Port of `FailTransientJSON`.
pub fn fail_transient_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct In {
        status: i64,
        code: String,
        msg: String,
        needs_tools: bool,
        needs_vision: bool,
        retry_after: String,
        retry_after_ms: String,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    let Some(classified) = failover::transient_classify(
        input.status,
        &input.code,
        &input.msg,
        input.needs_tools,
        input.needs_vision,
        &input.retry_after,
        &input.retry_after_ms,
    ) else {
        return out(json!({"transient": false}));
    };
    let mark = match classified.mark {
        failover::MarkAction::RateLimited(_) => "rateLimited",
        failover::MarkAction::Refused => "refused",
        failover::MarkAction::None => "none",
    };
    let mut cooldowns = failover::Cooldowns::new();
    let wait_ms = cooldowns.apply_mark("m", classified, 0);
    out(json!({
        "transient": true,
        "mark": mark,
        "waitSec": (wait_ms + 999) / 1000,
        "cooling": cooldowns.is_cooling_down("m", 0),
    }))
}

/// Port of `FailCapabilityJSON`.
pub fn fail_capability_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct In {
        body: Json,
        model: ModelIn,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    let body = router_translator::value::Value::parse(&input.body.to_string())
        .unwrap_or(router_translator::value::Value::Null);
    let model = ModelDef::from(input.model);
    let (needs_tools, needs_vision, incapable, what) = failover::capability(&body, &model);
    out(json!({
        "needsTools": needs_tools,
        "needsVision": needs_vision,
        "incapable": incapable,
        "what": what,
        "toolNames": failover::declared_tool_names(&body).into_iter().collect::<Vec<_>>(),
        "hasImage": failover::has_image(&model),
    }))
}

/// Port of `FailCooldownJSON`.
pub fn fail_cooldown_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Op {
        op: String,
        id: String,
        ms: i64,
    }
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct In {
        ops: Vec<Op>,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    let mut cooldowns = failover::Cooldowns::new();
    let mut results = Vec::new();
    for op in &input.ops {
        match op.op.as_str() {
            "rate" => cooldowns.mark_rate_limited(&op.id, op.ms, 0),
            "refused" => cooldowns.mark_refused(&op.id, 0),
            _ => {}
        }
        results.push(json!({
            "cooling": cooldowns.is_cooling_down(&op.id, 0),
            "remainingSec": (cooldowns.remaining_ms(&op.id, 0) + 999) / 1000,
        }));
    }
    out(json!({"results": results}))
}

/// Port of `FailEnvelopeJSON`.
pub fn fail_envelope_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct In {
        body: String,
        content_type: String,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    match failover::envelope_error(input.body.as_bytes(), Some(&input.content_type)) {
        Some(message) => out(json!({"message": message})),
        None => out(json!({"message": null})),
    }
}

/// Port of `FailPeekJSON`.
pub fn fail_peek_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct In {
        body: String,
        content_type: String,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    out(json!({"message": failover::peek_stream_error(
        input.body.as_bytes(),
        Some(&input.content_type),
    )}))
}

/// Port of `FailAllowedJSON`.
pub fn fail_allowed_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct In {
        header: String,
        security: SecurityIn,
        upstream: String,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    let security = SecurityConfig::from(input.security);
    out(json!({
        "failoverAllowed": failover::failover_allowed(Some(&input.header), &security),
        "crossProvider": failover::cross_provider_failover_allowed(&security),
        "upstreamAllowed": failover::upstream_allowed(&security, &input.upstream),
        "strict": security.strict(),
    }))
}

/// Port of `FailMaxAttemptsJSON`.
pub fn fail_max_attempts_json(state: String) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct In {
        queue_len: i64,
    }
    let Some(input) = parse::<In>(&state) else {
        return bad_state();
    };
    // Go: max(2, queueLen-1) with int64 wraparound.
    let attempts = failover::MAX_FAILOVER_RETRIES.max(input.queue_len.wrapping_sub(1));
    out(json!({"maxAttempts": attempts}))
}
