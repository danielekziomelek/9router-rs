//! Shared forward-path helpers inherited from the pre-correction
//! bansos-router-go dashboard unit (see audit in
//! `docs/PORTING.md`): relay state visibility, query
//! parsing, harness detection and usage extraction for the
//! activity store (which `/api` usage reads depend on).
//!
//! Recorded/diffed/gated in `porting/README.md`.
//! Payload objects are built in the original's Go map-marshal
//! (sorted-key) order; nested structs keep their Go field order.

use router_core::config_store::SecurityConfig;
use router_providers::zen_catalog::ModelDef;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

use crate::failover::upstream_allowed;

fn deduped(models: &[ModelDef]) -> Vec<&ModelDef> {
    let mut seen = std::collections::BTreeSet::new();
    models
        .iter()
        .filter(|model| seen.insert(model.id.as_str()))
        .collect()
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
/// the `x-9router-client` claim, else the user agent.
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
    } else if ua.starts_with("pi/") || has("pi/") || has("pi-coding-agent") {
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
    pub cache_creation: i64,
    pub cache_creation_1h: i64,
    pub reasoning: i64,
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
        cache_creation: 0,
        cache_creation_1h: 0,
        reasoning: 0,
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
    // Pricing counts follow Go `PricingTokens`, not the bansos
    // activity extraction above: flat cached_tokens wins when
    // positive over the nested details, cache-creation and its
    // 1-hour share are flat, reasoning comes from completion
    // details only. The activity cached count keeps the
    // recorded bansos precedence; cost reads these fields.
    if let Some(flat) = usage.get("cached_tokens").and_then(Value::as_f64)
        && go_int(flat) > 0
    {
        out.cached = go_int(flat);
        out.has_cached = true;
    }
    out.cache_creation = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_f64)
        .map_or(0, go_int);
    out.cache_creation_1h = usage
        .get("cache_creation_1h_input_tokens")
        .and_then(Value::as_f64)
        .map_or(0, go_int);
    out.reasoning = usage
        .get("completion_tokens_details")
        .and_then(|details| details.get("reasoning_tokens"))
        .and_then(Value::as_f64)
        .map_or(0, go_int);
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
    use router_core::config_store::load_from_bytes;

    #[test]
    fn relay_strict_locks_enabled_off() {
        let (config, _) = load_from_bytes(Some(br#"{"security":{"mode":"strict"}}"#));
        let state = visible_relay(
            parse_relay_state(Some(
                br#"{"enabled":true,"url":"https://relay.example","relays":[{"url":"https://relay.example","label":"main"}]}"#,
            )),
            &config.security,
        );
        assert!(!state.enabled);
        assert_eq!(state.url, "https://relay.example");
        assert_eq!(state.relays[0].label, "main");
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
