//! Zen executor: attempt build, 429 fingerprint rotation, catalog
//! fetch classification, and client error mapping.
//!
//! Ported from bansos-router-go `internal/server/chat.go` (forward
//! pipeline Zen parts) and `internal/upstreams/clients.go` (catalog
//! fetch) under rust-anything (`porting/README.md`).
//!
//! The gate contract: a free-tier 429 resends the same turn under a
//! fresh fingerprint, up to 3 rotations, reshaping to fingerprint
//! tools only on the final rotation; `prompt_cache_key` tracks the
//! session on the responses wire. Provider failures never reach the
//! client as 401/403 (see [`client_error`]).

use std::collections::BTreeMap;

use router_translator::ordered::ordered_marshal_with_order;
use router_translator::responses::chat_to_responses_body;
use router_translator::value::Value;

use crate::zen_catalog::{ModelDef, zen_classify_catalog};
use crate::zen_transform::{normalize_go_body, retry_shape, transform_request_body};

const MIN_REASONING_MAX_TOKENS: f64 = 8192.0;
const REASONING_HEADROOM: f64 = 4096.0;
/// Zen 429 fingerprint rotations per client request. Bound is 3:
/// one rotation proves a burned session/identity, a second covers
/// a colliding fresh identity, a third is the last cheap probe —
/// beyond that a uniform 429 is quota-shaped and further churn
/// only multiplies upstream load and latency before failover.
/// Daily-limit and long Retry-After 429s never rotate at all
/// (zero rotations, fixtured in `rotation_matrix`).
pub const MAX_ZEN_ROTATIONS: u32 = 3;

fn obj_get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let Value::Object(members) = value else {
        return None;
    };
    members.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn obj_set(value: &mut Value, key: &str, new: Value) {
    if let Value::Object(members) = value {
        members.retain(|(k, _)| k != key);
        members.push((key.to_string(), new));
    }
}

/// Clamp `max_completion_tokens`/`max_tokens` to the model limit,
/// with reasoning headroom.
pub fn clamp_max_tokens(body: &mut Value, max_tokens: i64, reasoning: bool) {
    if max_tokens <= 0 {
        return;
    }
    for field in ["max_completion_tokens", "max_tokens"] {
        let Some(value) = obj_get(body, field).and_then(Value::as_f64) else {
            continue;
        };
        if !matches!(obj_get(body, field), Some(Value::Number(_))) || value <= 0.0 {
            continue;
        }
        let wanted = if reasoning {
            (value + REASONING_HEADROOM).max(MIN_REASONING_MAX_TOKENS)
        } else {
            value
        };
        #[allow(clippy::cast_precision_loss)]
        let capped = wanted.min(max_tokens as f64);
        obj_set(body, field, Value::float(capped));
    }
}

fn parse_retry_after_header(header: &str) -> Option<i64> {
    if header.is_empty() {
        return None;
    }
    if let Ok(secs) = header.trim().parse::<f64>() {
        if secs > 0.0 {
            #[allow(clippy::cast_possible_truncation)]
            return Some((secs * 1000.0) as i64);
        }
        return None;
    }
    // HTTP-date form needs a clock; the executor passes message/header
    // seconds in practice. Named gap in the unit evidence.
    None
}

fn retry_after_from_message(msg: &str) -> Option<i64> {
    let lower = msg.to_lowercase();
    let mut search = 0;
    while let Some(at) = lower[search..].find("retry ") {
        let rest = &lower[search + at + 6..];
        let rest = if let Some(r) = rest.strip_prefix("after ") {
            r
        } else if let Some(r) = rest.strip_prefix("in ") {
            r
        } else {
            search += at + 6;
            continue;
        };
        let num_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b'.')
            .count();
        if num_len == 0 {
            search += at + 6;
            continue;
        }
        let Ok(n) = rest[..num_len].parse::<f64>() else {
            search += at + 6;
            continue;
        };
        let after = rest[num_len..]
            .strip_prefix(' ')
            .unwrap_or(&rest[num_len..]);
        let unit_len = after.bytes().take_while(u8::is_ascii_alphabetic).count();
        let unit = &after[..unit_len];
        let ms = match unit {
            "ms" => n,
            "m" | "min" | "minute" | "minutes" => n * 60_000.0,
            "s" | "sec" | "second" | "seconds" => n * 1000.0,
            _ => {
                search += at + 6;
                continue;
            }
        };
        #[allow(clippy::cast_possible_truncation)]
        return Some(ms as i64);
    }
    None
}

/// Retry wait from `Retry-After` / `Retry-After-Ms` headers or an
/// error message hint.
#[must_use]
pub fn retry_after_ms(retry_after: &str, retry_after_ms_header: &str, msg: &str) -> Option<i64> {
    if let Some(ms) = parse_retry_after_header(retry_after) {
        return Some(ms);
    }
    if let Ok(n) = retry_after_ms_header.parse::<f64>()
        && n > 0.0
    {
        #[allow(clippy::cast_possible_truncation)]
        return Some(n as i64);
    }
    if !msg.is_empty() {
        return retry_after_from_message(msg);
    }
    None
}

/// Client-facing error mapping for a forward failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientError {
    pub status: i64,
    pub typ: String,
    pub code: String,
    pub retry_after_sec: i64,
    pub retryable: bool,
}

/// Map an internal forward failure to the schema clients act on.
/// Provider deactivation (401/403/404) becomes retryable 503, never
/// a fatal auth error.
#[must_use]
pub fn client_error(status: i64, typ: &str, message: &str, retry_after: i64) -> ClientError {
    let mut retry_after_sec = (retry_after + 999) / 1000;
    let (status, typ, code, retryable) = if typ == "security_policy_error" {
        (
            status,
            "invalid_request_error",
            "security_policy_error",
            false,
        )
    } else if typ == "authentication_error" {
        (
            status,
            "authentication_error",
            "authentication_error",
            false,
        )
    } else if status == 429 {
        if retry_after_sec <= 0 {
            retry_after_sec = 60;
        }
        retry_after_sec = retry_after_sec.min(60);
        (429, "rate_limit_error", "rate_limit_exceeded", true)
    } else if matches!(status, 401 | 403 | 404) {
        if retry_after_sec <= 0 {
            retry_after_sec = 30;
        }
        retry_after_sec = retry_after_sec.min(60);
        (503, "server_error", "provider_unavailable", true)
    } else if status >= 500 {
        if retry_after_sec <= 0 {
            retry_after_sec = 5;
        }
        retry_after_sec = retry_after_sec.min(60);
        (status, "server_error", "upstream_error", true)
    } else if status == 400 && message.starts_with("unknown model") {
        (400, "invalid_request_error", "model_not_found", false)
    } else {
        (
            status,
            "invalid_request_error",
            "invalid_request_error",
            false,
        )
    };
    if !retryable {
        retry_after_sec = 0;
    }
    ClientError {
        status,
        typ: typ.to_string(),
        code: code.to_string(),
        retry_after_sec,
        retryable,
    }
}

/// Retry headers for a client error.
#[must_use]
pub fn retry_headers(error: &ClientError) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::from([
        ("Retry-After".to_string(), String::new()),
        ("x-9router-retryable".to_string(), "false".to_string()),
        ("x-should-retry".to_string(), "false".to_string()),
    ]);
    headers.remove("Retry-After");
    if error.retryable {
        headers.insert("x-should-retry".to_string(), "true".to_string());
        headers.insert("x-9router-retryable".to_string(), "true".to_string());
        if error.retry_after_sec > 0 {
            headers.insert("Retry-After".to_string(), error.retry_after_sec.to_string());
        }
    }
    headers
}

/// One Zen attempt: transformed body plus its wire encoding.
#[derive(Debug, Clone)]
pub struct AttemptPlan {
    pub transformed: Value,
    /// Wire bytes: ordered marshal on the chat wire; on the
    /// responses wire the ordered bytes parsed back and encoded
    /// through `chat_to_responses_body`, exactly as the original's
    /// `encode` closure does (translator sub-unit A).
    pub outbound: Vec<u8>,
    pub responses_wire: bool,
    pub model_id: String,
}

/// Encode a transformed body for the wire, as the original's
/// `encode` closure: responses wire goes ordered-bytes -> parse ->
/// `ChatToResponsesBody` -> `String()`; anything else (or a parse
/// failure) is the ordered marshal.
fn encode_outbound(transformed: &Value, responses_wire: bool, model_id: &str) -> Vec<u8> {
    let ordered = match transformed {
        Value::Object(members) => ordered_marshal_with_order(members, &[]),
        _ => Vec::new(),
    };
    if responses_wire && let Ok(parsed) = Value::parse_bytes(&ordered) {
        return chat_to_responses_body(&parsed, model_id)
            .to_json_string()
            .into_bytes();
    }
    ordered
}

/// Build a Zen attempt: model set, clamp, transform,
/// `prompt_cache_key` on the responses wire, ordered encode.
#[must_use]
pub fn attempt_plan(
    body: &Value,
    model_id: &str,
    wire_api: &str,
    max_tokens: i64,
    reasoning: bool,
    session: &str,
) -> AttemptPlan {
    let mut attempt_body = body.clone();
    obj_set(&mut attempt_body, "model", Value::from(model_id));
    clamp_max_tokens(&mut attempt_body, max_tokens, reasoning);
    let mut transformed = transform_request_body(&attempt_body, wire_api);
    let responses_wire = wire_api == "responses";
    if responses_wire && !session.is_empty() {
        obj_set(&mut transformed, "prompt_cache_key", Value::from(session));
    }
    let outbound = encode_outbound(&transformed, responses_wire, model_id);
    AttemptPlan {
        transformed,
        outbound,
        responses_wire,
        model_id: model_id.to_string(),
    }
}

/// Classify a catalog fetch from listing/index HTTP results.
/// `None` when the fetch fails (listing non-2xx/malformed/empty, or
/// index malformed); a non-2xx index degrades to no index.
#[must_use]
pub fn classify_catalog_fetch(
    listing_status: i64,
    listing_body: &str,
    index_status: i64,
    index_body: &str,
) -> Option<Vec<ModelDef>> {
    if !(200..=299).contains(&listing_status) {
        return None;
    }
    let listing = Value::parse(listing_body).ok()?;
    let indexed = if (200..=299).contains(&index_status) {
        let envelope = Value::parse(index_body).ok()?;
        match obj_get(&envelope, "opencode") {
            None => Value::Undefined,
            Some(opencode) => {
                if !matches!(opencode, Value::Object(_)) {
                    return None;
                }
                obj_get(opencode, "models")
                    .cloned()
                    .unwrap_or(Value::Undefined)
            }
        }
    } else {
        Value::Undefined
    };
    zen_classify_catalog(&listing, &indexed)
}

/// Parse a request body the way the server does (Go map shape).
#[must_use]
pub fn parse_request_body(body_json: &str) -> Option<Value> {
    let value = Value::parse(body_json).ok()?;
    if !matches!(value, Value::Object(_)) {
        return None;
    }
    normalize_go_body(&value)
}

/// Outcome of a Zen execution: final status/headers/body plus how
/// many fingerprint rotations were spent.
#[derive(Debug)]
pub struct ZenOutcome {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    pub rotations: u32,
}

/// Outbound gate-shape self-check before any 429 rotation: the
/// transformed body must carry forced streaming, the `<env>` system
/// block, and at least the read+shell allowlisted fingerprint
/// tools. A shape-invalid 429 is our bug, not a burned session —
/// rotating identity cannot fix it and only churns.
#[must_use]
pub fn gate_shape_ok(transformed: &Value) -> bool {
    if obj_get(transformed, "stream") != Some(&Value::Bool(true)) {
        return false;
    }
    let Some(Value::Array(messages)) = obj_get(transformed, "messages") else {
        return false;
    };
    let has_env = messages.iter().any(|m| {
        obj_get(m, "role") == Some(&Value::from("system"))
            && match obj_get(m, "content") {
                Some(Value::String(s)) => s.contains("</env>"),
                Some(Value::Array(parts)) => parts.iter().any(|part| {
                    matches!(obj_get(part, "text"), Some(Value::String(t)) if t.contains("</env>"))
                }),
                _ => false,
            }
    });
    if !has_env {
        return false;
    }
    let Some(Value::Array(tools)) = obj_get(transformed, "tools") else {
        return false;
    };
    let names: Vec<String> = tools
        .iter()
        .filter_map(|tool| {
            obj_get(tool, "name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    obj_get(tool, "function")
                        .and_then(|f| obj_get(f, "name"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
        })
        .collect();
    names.iter().any(|n| n == "read") && names.iter().any(|n| n == "shell")
}

/// 429 rotation decision. Identity rotation on 429 is our kept
/// improvement (Jayden 2026-12-23); this refines when it fires.
/// Uniform Zen 429s are indistinguishable from quota, so the
/// outbound shape is checked first and daily/long waits never churn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RotationDecision {
    /// Rotate identity (after waiting `wait_ms`, bounded small).
    Rotate { wait_ms: i64 },
    /// Do not rotate; surface the 429 for failover/client retry.
    NoRotate(&'static str),
}

/// Classify a Zen 429 for rotation. `rotations` already spent.
#[must_use]
pub fn rotation_decision(
    shape_ok: bool,
    rotations: u32,
    resp_headers: &BTreeMap<String, String>,
    resp_body: &[u8],
) -> RotationDecision {
    if !shape_ok {
        return RotationDecision::NoRotate("shape-invalid");
    }
    if rotations >= MAX_ZEN_ROTATIONS {
        return RotationDecision::NoRotate("bounded-attempts");
    }
    if resp_headers.get("x-should-retry").map(String::as_str) == Some("false") {
        return RotationDecision::NoRotate("x-should-retry-false");
    }
    let body = String::from_utf8_lossy(resp_body).to_lowercase();
    let wait = retry_after_ms(
        resp_headers.get("retry-after").map_or("", String::as_str),
        resp_headers
            .get("retry-after-ms")
            .map_or("", String::as_str),
        &body,
    );
    if body.contains("daily") || wait.is_some_and(|ms| ms > 3_600_000) {
        return RotationDecision::NoRotate("daily-limit");
    }
    let session_shaped = ["session", "identity", "fingerprint"]
        .iter()
        .any(|word| body.contains(word));
    if session_shaped && rotations >= 1 {
        return RotationDecision::NoRotate("session-shaped-once");
    }
    match wait {
        Some(ms) if ms > 2_000 => RotationDecision::NoRotate("retry-after"),
        Some(ms) => RotationDecision::Rotate { wait_ms: ms },
        None => RotationDecision::Rotate { wait_ms: 0 },
    }
}

/// Execute one Zen turn with 429 fingerprint rotation.
///
/// `send` performs one HTTP POST (url, headers, payload) and returns
/// (status, headers, body). `rotate` mints/adopts the next identity
/// header set (lowercase keys, multi-value shape) — the caller
/// owns the identity store lock and CAS generation, so execution
/// itself never holds the lock across HTTP and parallel panel
/// legs run truly concurrently. Rotation only happens on the
/// free lane (`free_auth`), while rotation is enabled, and while
/// the upstream does not say `x-should-retry: false`; the final
/// rotation reshapes to fingerprint tools and refreshes
/// `prompt_cache_key`.
///
/// # Errors
/// Propagates the first send error when no response was received; a
/// send error mid-rotation surfaces as a 502 outcome, matching the
/// original.
#[allow(clippy::too_many_arguments)] // one recorded attempt loop
pub async fn execute_zen<F, Fut, R, RFut>(
    url: &str,
    plan: &AttemptPlan,
    wire_api: &str,
    headers: BTreeMap<String, String>,
    free_auth: bool,
    rotation_disabled: bool,
    mut rotate: R,
    mut send: F,
) -> Result<ZenOutcome, String>
where
    F: FnMut(String, BTreeMap<String, String>, Vec<u8>) -> Fut,
    Fut: std::future::Future<Output = Result<(u16, BTreeMap<String, String>, Vec<u8>), String>>,
    R: FnMut(BTreeMap<String, Vec<String>>) -> RFut,
    RFut: std::future::Future<Output = Result<BTreeMap<String, Vec<String>>, String>>,
{
    let (mut status, mut resp_headers, mut resp_body) =
        send(url.to_string(), headers.clone(), plan.outbound.clone()).await?;
    let mut headers = headers;
    let mut rotations = 0;
    let shape_ok = gate_shape_ok(&plan.transformed);
    while status == 429 && free_auth && !rotation_disabled {
        let wait_ms = match rotation_decision(shape_ok, rotations, &resp_headers, &resp_body) {
            RotationDecision::Rotate { wait_ms } => wait_ms,
            RotationDecision::NoRotate(_) => break,
        };
        if wait_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(
                u64::try_from(wait_ms).unwrap_or(0),
            ));
        }
        let prev: BTreeMap<String, Vec<String>> = headers
            .iter()
            .map(|(k, v)| (k.clone(), vec![v.clone()]))
            .collect();
        let rotated = rotate(prev).await?;
        headers = rotated
            .into_iter()
            .filter_map(|(k, vs)| vs.into_iter().next().map(|v| (k, v)))
            .collect();
        rotations += 1;
        let mut payload = plan.transformed.clone();
        if rotations >= MAX_ZEN_ROTATIONS
            && let Some(shaped) = retry_shape(&payload, wire_api)
        {
            payload = shaped;
        }
        if plan.responses_wire
            && let Some(session) = headers.get("x-opencode-session")
            && !session.is_empty()
        {
            obj_set(
                &mut payload,
                "prompt_cache_key",
                Value::from(session.as_str()),
            );
        }
        let outbound = encode_outbound(&payload, plan.responses_wire, &plan.model_id);
        match send(url.to_string(), headers.clone(), outbound).await {
            Ok((s, h, b)) => {
                status = s;
                resp_headers = h;
                resp_body = b;
            }
            Err(_) => {
                return Ok(ZenOutcome {
                    status: 502,
                    headers: BTreeMap::new(),
                    body: Vec::new(),
                    rotations,
                });
            }
        }
    }
    Ok(ZenOutcome {
        status,
        headers: resp_headers,
        body: resp_body,
        rotations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_reasoning_headroom() {
        let mut body = parse_request_body(r#"{"max_tokens":100}"#).expect("parse");
        clamp_max_tokens(&mut body, 8192, true);
        assert_eq!(
            obj_get(&body, "max_tokens").and_then(Value::as_f64),
            Some(8192.0)
        );
    }

    #[test]
    fn retry_after_hints() {
        assert_eq!(retry_after_ms("120", "", ""), Some(120_000));
        assert_eq!(retry_after_ms("", "", "retry after 30s"), Some(30_000));
        assert_eq!(retry_after_ms("", "", "no hint"), None);
    }

    #[test]
    fn provider_auth_becomes_retryable_503() {
        let error = client_error(401, "", "no", 0);
        assert_eq!(error.status, 503);
        assert!(error.retryable);
        assert_eq!(error.retry_after_sec, 30);
    }

    #[test]
    fn responses_wire_outbound_is_encoded() {
        let body = parse_request_body(
            r#"{"model":"x","messages":[{"role":"system","content":"be terse"},{"role":"user","content":"hi"}]}"#,
        )
        .expect("parse");
        let plan = attempt_plan(&body, "m1", "responses", 0, false, "ses_1");
        let outbound = String::from_utf8(plan.outbound).expect("utf8");
        assert!(
            outbound.contains(r#""input":[{"role":"user""#),
            "{outbound}"
        );
        assert!(outbound.contains(r#""instructions":"#), "{outbound}");
        assert!(
            outbound.contains(r#""prompt_cache_key":"ses_1""#),
            "{outbound}"
        );
        assert!(!outbound.contains(r#""messages""#), "{outbound}");
    }

    #[test]
    fn rotation_matrix() {
        let none = BTreeMap::new();
        // Shape-invalid: never rotate (our bug, not burned session).
        assert_eq!(
            rotation_decision(false, 0, &none, b"rate limited"),
            RotationDecision::NoRotate("shape-invalid")
        );
        // Session-shaped: rotate once, then stop.
        assert_eq!(
            rotation_decision(true, 0, &none, b"session rate limited"),
            RotationDecision::Rotate { wait_ms: 0 }
        );
        assert_eq!(
            rotation_decision(true, 1, &none, b"session rate limited"),
            RotationDecision::NoRotate("session-shaped-once")
        );
        // Daily limit: no churn, surface for failover.
        assert_eq!(
            rotation_decision(true, 0, &none, b"daily limit reached"),
            RotationDecision::NoRotate("daily-limit")
        );
        // Standard: short Retry-After waits then rotates; long honoured.
        let short = BTreeMap::from([("retry-after".to_string(), "1".to_string())]);
        assert_eq!(
            rotation_decision(true, 0, &short, b"slow down"),
            RotationDecision::Rotate { wait_ms: 1000 }
        );
        let long = BTreeMap::from([("retry-after".to_string(), "60".to_string())]);
        assert_eq!(
            rotation_decision(true, 0, &long, b"slow down"),
            RotationDecision::NoRotate("retry-after")
        );
        // Bounded attempts + upstream no-retry.
        assert_eq!(
            rotation_decision(true, MAX_ZEN_ROTATIONS, &none, b"slow down"),
            RotationDecision::NoRotate("bounded-attempts")
        );
        let no = BTreeMap::from([("x-should-retry".to_string(), "false".to_string())]);
        assert_eq!(
            rotation_decision(true, 0, &no, b"slow down"),
            RotationDecision::NoRotate("x-should-retry-false")
        );
        // Gate shape: transformed attempt passes; raw body fails.
        let body =
            parse_request_body(r#"{"model":"x","messages":[{"role":"user","content":"hi"}]}"#)
                .expect("parse");
        let plan = attempt_plan(&body, "m1", "chat", 0, false, "ses_1");
        assert!(gate_shape_ok(&plan.transformed));
        assert!(!gate_shape_ok(&body));
    }

    #[test]
    fn catalog_fetch_classification() {
        let listing = r#"{"data":[{"id":"big-pickle","type":"chat"}]}"#;
        let index = r#"{"opencode":{"models":{"big-pickle":{"cost":{"input":0,"output":0}}}}}"#;
        let models = classify_catalog_fetch(200, listing, 200, index).expect("models");
        assert_eq!(models.len(), 1);
        assert!(classify_catalog_fetch(500, listing, 200, index).is_none());
        assert!(classify_catalog_fetch(200, listing, 200, "not json").is_none());
    }
}
