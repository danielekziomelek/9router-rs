//! Rust port of the usage recording wrappers (state JSON in (canonical JSON),
//! canonical JSON out, over the shipped
//! `crates/router-server/src/dashboard_usage.rs`, copied
//! verbatim into this crate (`src/dashboard_usage.rs` with
//! its `src/activity.rs` dependency; refresh with `cp` from
//! the shipped files) so the recording diffs the real views.

use serde::Deserialize;
use serde_json::{Value, json};

#[path = "activity.rs"]
pub mod activity;
#[path = "dashboard_usage.rs"]
pub mod dashboard_usage;

use activity::{Event, InFlight, Tz};

const BAD_STATE: &str = "{\"error\":\"bad state\"}";
const DAY_MS: i64 = 86_400_000;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct RecordEvent {
    id: Option<i64>,
    timestamp: Option<i64>,
    kind: Option<String>,
    model: Option<String>,
    requested_model: Option<String>,
    upstream: Option<String>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    cached_tokens: Option<i64>,
    duration_ms: Option<i64>,
    status: Option<String>,
    status_code: Option<i64>,
    finish_reason: Option<String>,
    tool_calls: Option<i64>,
    failover_from: Option<String>,
    client: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct RecordFlight {
    id: Option<i64>,
    timestamp: Option<i64>,
    client: Option<String>,
    model: Option<String>,
    requested_model: Option<String>,
    upstream: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct RecordState {
    events: Option<Vec<RecordEvent>>,
    in_flight: Option<Vec<RecordFlight>>,
    period: Option<String>,
    views: Option<String>,
    now_ms: Option<i64>,
    tz_offset_sec: Option<i64>,
    limit: Option<String>,
    offset: Option<String>,
    id: Option<String>,
    connection_id: Option<String>,
    page: Option<String>,
    cache_limit: Option<String>,
    since: Option<String>,
    trend_hours: Option<String>,
}

struct State {
    events: Vec<Event>,
    in_flight: Vec<InFlight>,
    period: String,
    views: Option<String>,
    now_ms: i64,
    tz_offset_sec: i64,
    limit: Option<String>,
    offset: Option<String>,
    id: String,
    connection_id: String,
    page: Option<String>,
    cache_limit: Option<String>,
    since: Option<String>,
    trend_hours: Option<String>,
}

fn decode(state: &str) -> Option<State> {
    let raw: RecordState = serde_json::from_str(state).ok()?;
    let record_events = raw.events.unwrap_or_default();
    let record_flights = raw.in_flight.unwrap_or_default();
    let now_ms = raw.now_ms.unwrap_or(0);
    if record_events.len() > 500 || record_flights.len() > 100 {
        return None;
    }
    if !(0..=4_102_444_800_000).contains(&now_ms) {
        return None;
    }
    if !(-86_400..=86_400).contains(&raw.tz_offset_sec.unwrap_or(0)) {
        return None;
    }
    let mut seen_ids = std::collections::BTreeSet::new();
    let mut events = Vec::with_capacity(record_events.len());
    for e in record_events {
        let kind = e.kind.unwrap_or_default();
        if !matches!(kind.as_str(), "chat" | "responses" | "anthropic") {
            return None;
        }
        let status = e.status.unwrap_or_default();
        if status != "ok" && status != "error" {
            return None;
        }
        let timestamp = e.timestamp.unwrap_or(0);
        if timestamp < 0 || timestamp > now_ms + 7 * DAY_MS {
            return None;
        }
        let model = e.model.unwrap_or_default();
        if !seen_ids.insert(format!("{timestamp}-{model}")) {
            return None;
        }
        events.push(Event {
            id: e.id.unwrap_or(0),
            timestamp,
            kind,
            requested_model: e.requested_model.unwrap_or_default(),
            model,
            upstream: e.upstream.unwrap_or_default(),
            input_tokens: e.input_tokens.unwrap_or(0),
            output_tokens: e.output_tokens.unwrap_or(0),
            cached_tokens: e.cached_tokens,
            duration_ms: e.duration_ms.unwrap_or(0),
            status,
            status_code: e.status_code,
            finish_reason: e.finish_reason.unwrap_or_default(),
            tool_calls: e.tool_calls,
            failover_from: e.failover_from.unwrap_or_default(),
            client: e.client.unwrap_or_default(),
        });
    }
    Some(State {
        events,
        in_flight: record_flights
            .into_iter()
            .map(|f| InFlight {
                id: f.id.unwrap_or(0),
                timestamp: f.timestamp.unwrap_or(0),
                client: f.client.unwrap_or_default(),
                model: f.model.unwrap_or_default(),
                requested_model: f.requested_model.unwrap_or_default(),
                upstream: f.upstream.unwrap_or_default(),
            })
            .collect(),
        period: raw.period.unwrap_or_default(),
        views: raw.views,
        now_ms,
        tz_offset_sec: raw.tz_offset_sec.unwrap_or(0),
        limit: raw.limit,
        offset: raw.offset,
        id: raw.id.unwrap_or_default(),
        connection_id: raw.connection_id.unwrap_or_default(),
        page: raw.page,
        cache_limit: raw.cache_limit,
        since: raw.since,
        trend_hours: raw.trend_hours,
    })
}

fn query_safe(values: &[Option<&str>]) -> bool {
    values.iter().flatten().all(|value| {
        value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ',' | '.' | '_' | '-'))
    })
}

/// Canonical form: object keys sorted at every depth, numbers
/// float64-rounded the way the Go wrapper's marshal/unmarshal
/// round-trip rounds them.
fn canonical(value: &Value) -> String {
    fn go_number(n: &serde_json::Number) -> String {
        let f = n.as_f64().unwrap_or(0.0);
        if f == 0.0 {
            return "0".to_string();
        }
        let abs = f.abs();
        if (1e-6..1e21).contains(&abs) {
            // Go encoding/json 'f' format, shortest digits.
            let text = format!("{f}");
            text.strip_suffix(".0").map_or(text.clone(), str::to_string)
        } else {
            // Go 'e' format: d.dddde±dd with at least two
            // exponent digits.
            let text = format!("{f:e}");
            let (mantissa, exp) = text.split_once('e').unwrap_or((&text, "0"));
            let exp: i32 = exp.parse().unwrap_or(0);
            format!("{mantissa}e{exp:+03}")
        }
    }
    fn write(value: &Value, out: &mut String) {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                out.push('{');
                for (i, key) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(key).unwrap_or_default());
                    out.push(':');
                    write(&map[*key], out);
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(item, out);
                }
                out.push(']');
            }
            Value::Number(n) => out.push_str(&go_number(n)),
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    write(value, &mut out);
    out
}

fn tz_of(state: &State) -> Tz {
    Tz::fixed(i32::try_from(state.tz_offset_sec).unwrap_or(0))
}

pub fn usage_period_json(state: String) -> Result<String, String> {
    let Some(state) = decode(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    Ok(canonical(&dashboard_usage::period_resolution(
        &state.period,
        state.views.as_deref(),
        state.now_ms,
        &tz_of(&state),
    )))
}

pub fn usage_stats_json(state: String) -> Result<String, String> {
    let Some(state) = decode(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    if state.tz_offset_sec != 0
        || !state.in_flight.is_empty()
        || !query_safe(&[Some(&state.period), state.views.as_deref()])
        || state
            .events
            .iter()
            .any(|e| e.status != "ok" && e.timestamp > state.now_ms - 10_000)
    {
        return Ok(BAD_STATE.to_string());
    }
    let tz = tz_of(&state);
    let resolution = dashboard_usage::period_resolution(
        &state.period,
        state.views.as_deref(),
        state.now_ms,
        &tz,
    );
    let mut view = dashboard_usage::usage_stats_view(
        &state.events,
        &[],
        &state.period,
        state.views.as_deref(),
        state.now_ms,
        &tz,
    );
    if resolution["daily"] != json!(true) {
        // Raw windows record the fold only; active/recent/
        // pending are recorded by the daily handler case and
        // the stream wrapper.
        view["activeRequests"] = json!([]);
        view["recentRequests"] = json!([]);
        view["errorProvider"] = json!("");
        view["pending"] = json!({"byModel": {}, "byAccount": {}});
    }
    Ok(canonical(&view))
}

pub fn usage_chart_json(state: String) -> Result<String, String> {
    let Some(state) = decode(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    if state.tz_offset_sec != 0 || !query_safe(&[Some(&state.period)]) {
        return Ok(BAD_STATE.to_string());
    }
    let tz = tz_of(&state);
    let resolution = dashboard_usage::period_resolution(&state.period, None, state.now_ms, &tz);
    if resolution["chartKind"] == json!("month") {
        return Ok(canonical(&json!({
            "chartKind": resolution["chartKind"],
            "chartCount": resolution["chartCount"],
        })));
    }
    let mut view =
        dashboard_usage::usage_chart_view(&state.events, &state.period, state.now_ms, &tz);
    if let Value::Array(buckets) = &mut view {
        for (i, bucket) in buckets.iter_mut().enumerate() {
            bucket["label"] = json!(format!("bucket-{i}"));
        }
    }
    Ok(canonical(&view))
}

pub fn usage_dashboard_json(state: String) -> Result<String, String> {
    let Some(state) = decode(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    if state.tz_offset_sec != 0 {
        return Ok(BAD_STATE.to_string());
    }
    Ok(canonical(&dashboard_usage::usage_dashboard_view(
        &state.events,
        state.now_ms,
        &tz_of(&state),
    )))
}

pub fn usage_details_json(state: String) -> Result<String, String> {
    let Some(state) = decode(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    if state.tz_offset_sec != 0
        || !query_safe(&[
            Some(&state.period),
            state.limit.as_deref(),
            state.offset.as_deref(),
        ])
    {
        return Ok(BAD_STATE.to_string());
    }
    Ok(canonical(&dashboard_usage::request_details_view(
        &state.events,
        state.limit.as_deref(),
        state.offset.as_deref(),
        &state.period,
        state.now_ms,
        &tz_of(&state),
    )))
}

pub fn usage_detail_json(state: String) -> Result<String, String> {
    let Some(state) = decode(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    if state.tz_offset_sec != 0 {
        return Ok(BAD_STATE.to_string());
    }
    let (status, body) = dashboard_usage::request_detail_view(&state.events, &state.id);
    Ok(canonical(&json!({"status": status, "body": body})))
}

pub fn usage_stream_json(state: String) -> Result<String, String> {
    let Some(state) = decode(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    let mut view =
        dashboard_usage::usage_stream_payload(&state.events, &state.in_flight, state.now_ms);
    // Active order is map iteration in Go; the recording
    // sorts it, and so does the port.
    if let Value::Array(active) = &mut view["activeRequests"] {
        active.sort_by(|a, b| {
            let key = |item: &Value| {
                (
                    item["account"].as_str().unwrap_or("").to_string(),
                    item["model"].as_str().unwrap_or("").to_string(),
                    item["provider"].as_str().unwrap_or("").to_string(),
                )
            };
            key(a).cmp(&key(b))
        });
    }
    Ok(canonical(&view))
}

pub fn usage_empty_json(state: String) -> Result<String, String> {
    let Some(state) = decode(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    if !query_safe(&[
        Some(&state.period),
        Some(&state.connection_id),
        state.page.as_deref(),
        state.cache_limit.as_deref(),
        state.since.as_deref(),
        state.trend_hours.as_deref(),
    ]) {
        return Ok(BAD_STATE.to_string());
    }
    let tz = tz_of(&state);
    let cache = dashboard_usage::cache_stats_view(
        Some(&state.period),
        state.since.as_deref(),
        state.trend_hours.as_deref(),
        state.now_ms,
        &tz,
    );
    let entries =
        dashboard_usage::cache_entries_view(state.page.as_deref(), state.cache_limit.as_deref());
    let compression = dashboard_usage::compression_analytics_view(
        Some(&state.period),
        state.since.as_deref(),
        state.now_ms,
        &tz,
    );
    let api_keys = dashboard_usage::usage_api_keys_view(&state.period, state.now_ms, &tz);
    let (connection_status, connection) =
        dashboard_usage::connection_usage_view(&state.connection_id);
    Ok(canonical(&json!({
        "cache": {"status": 200, "body": cache},
        "entries": {"status": 200, "body": entries},
        "compression": {"status": 200, "body": compression},
        "apiKeys": {"status": 200, "body": api_keys},
        "connection": {"status": connection_status, "body": connection},
    })))
}
