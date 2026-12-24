//! Dashboard usage `/api` read views: pure `serde_json::Value`
//! builders over the [`super::activity`] event store, porting
//! 9router-go's usage handlers (`usage_stats.go`, `usage_chart.go`,
//! `usage_dashboard.go`, `usage_stats_details.go`,
//! `usage_stream.go`, dashboard `usage.go` /
//! `usage_by_api_key.go` / `cache.go` /
//! `compression_analytics.go`, `internal/analyticsrange`).
//! Recorded/diffed/gated in
//! `porting/README.md`.
//!
//! Mapping (this router has no `usageHistory` / `usageDaily` /
//! `requestDetails` tables; activity events are the ledger). The
//! views emulate the Go writers, then the Go readers:
//!
//! | activity event | Go equivalent |
//! | --- | --- |
//! | `status: "ok"` | one `usageHistory` row (`success`), one daily success increment, one `requestDetails` success row |
//! | `status: "error"` | one daily error increment (`byProvider`/`byModel` requests+errors), one `requestDetails` error row; no history row, no tokens |
//! | `upstream: "zen"` / `"kilo"` | provider + connection `opencode` / `kilocode` (the synthetic keyless-lane connections); other upstreams pass through with no connection |
//! | `kind: "chat"` / `"responses"` / `"anthropic"` | endpoint `/v1/chat/completions` / `/v1/responses` / `/v1/messages`, protocol `OpenAI-Chat` / `OpenAI-Chat` / `Claude-Messages` |
//! | client key attribution (1a-ii) | events carry `apiKeyId` + name/display snapshots; `byApiKey` buckets per key id (deleted keys keep their snapshot label), no-key events stay the `local-no-key` bucket; detail `request.messages` is `[]`, `response.content` is `""`; `cost` is the priced activity cost (0 for free/unpriced) |
//!
//! Consequences inherited from the originals, kept deliberately:
//! a daily stats window (`<n>d`, `all`) reads the most recent
//! `n` UTC day-rows that have data (not `n` calendar days) and
//! double-counts errors in `totalRequests` (the daily error
//! writer increments both `requests` and `errors`, and the
//! handler adds them); a raw window (`today`, `24h`, `month`,
//! `<n>h`) counts errors once, from the detail rows. Daily
//! buckets carry no `lastUsed`; raw buckets do. Cache analytics
//! has no store here and serves the recorded empty shape;
//! compression analytics aggregates RTK `tokensSaved` +
//! per-filter counts from activity events (empty shape when
//! nothing saved). The per-client-key usage
//! view groups the same events by `apiKeyId` (1a-ii).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Map, Value, json};

use super::activity::{
    Event, InFlight, Tz, civil_from_days, day_start_of, days_from_civil, local_civil,
};

const DAY_MS: i64 = 86_400_000;
const HOUR_MS: i64 = 3_600_000;
/// `allUsageDays`: the daily-row bound for an unbounded period.
const ALL_USAGE_DAYS: i64 = 3650;
/// `analyticsrange.maxWindowHours`.
const MAX_WINDOW_HOURS: i64 = 10 * 365 * 24;

// ---------- shared mapping ----------

/// Dashboard provider id for an activity upstream: the two
/// keyless lanes take their synthetic connection's provider id,
/// anything else passes through unchanged.
fn provider_of(upstream: &str) -> &str {
    match upstream {
        "zen" => "opencode",
        "kilo" => "kilocode",
        other => other,
    }
}

/// Synthetic connection id for an upstream, when one exists.
fn connection_of(upstream: &str) -> Option<&'static str> {
    match upstream {
        "zen" => Some("opencode"),
        "kilo" => Some("kilocode"),
        _ => None,
    }
}

/// Display name of a synthetic connection (`connMap` in Go,
/// built from the connection rows `dashboard_api` serves).
fn connection_name(connection_id: &str) -> Option<&'static str> {
    match connection_id {
        "opencode" => Some("OpenCode Free"),
        "kilocode" => Some("Kilo Code"),
        _ => None,
    }
}

fn endpoint_of(kind: &str) -> &'static str {
    match kind {
        "chat" => "/v1/chat/completions",
        "responses" => "/v1/responses",
        "anthropic" => "/v1/messages",
        _ => "",
    }
}

fn protocol_of(kind: &str) -> &'static str {
    // Go `resolveProtocol`: only the messages endpoint is special.
    if kind == "anthropic" {
        "Claude-Messages"
    } else {
        "OpenAI-Chat"
    }
}

fn is_ok(event: &Event) -> bool {
    event.status == "ok"
}

fn cached_of(event: &Event) -> i64 {
    event.cached_tokens.unwrap_or(0)
}

/// UTC RFC3339 at second precision (`time.RFC3339` on a UTC
/// time): the `usageHistory` timestamp format.
fn rfc3339_s(ts_ms: i64) -> String {
    let days = ts_ms.div_euclid(DAY_MS);
    let day_ms = ts_ms.rem_euclid(DAY_MS);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        day_ms / HOUR_MS,
        (day_ms / 60_000) % 60,
        (day_ms / 1000) % 60
    )
}

/// UTC timestamp at millisecond precision
/// (`2006-01-02T15:04:05.000Z`): the `requestDetails` format.
fn rfc3339_ms(ts_ms: i64) -> String {
    format!("{}.{:03}Z", &rfc3339_s(ts_ms)[..19], ts_ms.rem_euclid(1000))
}

/// UTC calendar day key (`2006-01-02`), the daily-row key.
fn utc_day_key(ts_ms: i64) -> String {
    let (year, month, day) = civil_from_days(ts_ms.div_euclid(DAY_MS));
    format!("{year:04}-{month:02}-{day:02}")
}

/// Go `math.Round(n*10)/10` (`round1`): half away from zero.
fn round1(n: f64) -> f64 {
    (n * 10.0).round() / 10.0
}

/// JSON number for an `f64` the way Go marshals it: integral
/// values stay integral (`0`, not `0.0`).
fn num(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        #[allow(clippy::cast_possible_truncation)]
        return json!(n as i64);
    }
    serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
}

/// The `handlerutil.WriteJSONError` envelope.
pub fn usage_error_view(status: u16, message: &str) -> Value {
    let (err_type, err_code) = match status {
        401 => ("authentication_error", "invalid_api_key"),
        404 => ("invalid_request_error", "model_not_found"),
        405 => ("invalid_request_error", "method_not_allowed"),
        500 => ("server_error", "internal_server_error"),
        _ => ("invalid_request_error", "bad_request"),
    };
    let code = if matches!(status, 400 | 401 | 404 | 405 | 500) {
        err_code.to_string()
    } else {
        status.to_string()
    };
    json!({ "error": { "message": message, "type": err_type, "code": code } })
}

// ---------- period resolution ----------

/// `usagePeriodCount`: a positive `<n><unit>` count, no sign or
/// decimal part (Go `strconv.Atoi` also accepts a leading `+`).
fn period_count(raw: &str, unit: char) -> Option<i64> {
    let digits = raw.strip_suffix(unit)?;
    if digits.is_empty() {
        return None;
    }
    let n: i64 = digits.parse().ok()?;
    (n > 0).then_some(n)
}

enum StatsWindow {
    /// Raw-history window starting at this instant (ms).
    Since(i64),
    /// Daily-rollup window: the most recent `days` day-rows.
    Daily(i64),
}

/// `resolveUsagePeriod`. Empty defaults to `today`; unknown
/// input falls back to the 7-day daily window.
fn resolve_stats_window(raw: &str, now_ms: i64, tz: &Tz) -> StatsWindow {
    let raw = if raw.is_empty() { "today" } else { raw };
    match raw {
        "today" => return StatsWindow::Since(day_start_of(tz, now_ms)),
        "24h" => return StatsWindow::Since(now_ms - 24 * HOUR_MS),
        "month" => {
            let (year, month, _) = local_civil(tz, now_ms);
            return StatsWindow::Since(tz.day_start_ms(year, month, 1));
        }
        "all" => return StatsWindow::Daily(ALL_USAGE_DAYS),
        _ => {}
    }
    if let Some(n) = period_count(raw, 'd') {
        return StatsWindow::Daily(n);
    }
    if let Some(n) = period_count(raw, 'h') {
        return StatsWindow::Since(now_ms.saturating_sub(n.saturating_mul(HOUR_MS)));
    }
    StatsWindow::Daily(7)
}

#[derive(Clone, Copy, Default)]
#[allow(clippy::struct_excessive_bools)] // mirrors usageStatsViews
struct Views {
    model: bool,
    account: bool,
    api_key: bool,
    endpoint: bool,
}

/// `parseUsageStatsViews`: empty means every breakdown, `none`
/// means totals only (byProvider is always built), unknown
/// names are ignored.
fn parse_views(raw: Option<&str>) -> Views {
    let Some(raw) = raw.filter(|raw| !raw.trim().is_empty()) else {
        return Views {
            model: true,
            account: true,
            api_key: true,
            endpoint: true,
        };
    };
    let mut views = Views::default();
    for name in raw.split(',') {
        match name.trim() {
            "none" => return Views::default(),
            "model" => views.model = true,
            "account" => views.account = true,
            "apiKey" => views.api_key = true,
            "endpoint" => views.endpoint = true,
            _ => {}
        }
    }
    views
}

/// A resolved `analyticsrange.Window`: inclusive cutoff (ms,
/// truncated to the second) or unbounded, plus its hour width.
struct AnalyticsWindow {
    cutoff_ms: Option<i64>,
    // Width in hours, kept for parity with
    // `analyticsrange.Window.Hours`; no view reads it yet.
    #[allow(dead_code)]
    hours: i64,
}

impl AnalyticsWindow {
    fn label(&self, requested: &str) -> String {
        if self.cutoff_ms.is_none() {
            "all".to_string()
        } else {
            requested.to_string()
        }
    }
}

fn analytics_bounded(now_ms: i64, cutoff_ms: i64) -> AnalyticsWindow {
    let cutoff_ms = cutoff_ms.div_euclid(1000) * 1000;
    let hours = ((now_ms - cutoff_ms) / HOUR_MS + 1).min(MAX_WINDOW_HOURS);
    AnalyticsWindow {
        cutoff_ms: Some(cutoff_ms),
        hours,
    }
}

/// `analyticsrange.count`: positive count, clamped to the
/// ceiling rather than rejected.
fn analytics_count(raw: &str, unit: char) -> Option<i64> {
    let digits = raw.strip_suffix(unit)?;
    if digits.len() + 1 < 2 {
        return None;
    }
    let n: i64 = digits.parse().ok()?;
    (n > 0).then(|| n.min(MAX_WINDOW_HOURS))
}

/// `analyticsrange.Resolve`: case-insensitive, trimmed;
/// unrecognised input falls back to 24h. Unlike the stats
/// resolver, `<n>d` here is a rolling window, not daily rows.
fn resolve_analytics_window(raw: &str, now_ms: i64, tz: &Tz) -> AnalyticsWindow {
    let raw = raw.trim().to_lowercase();
    match raw.as_str() {
        "" | "24h" => return analytics_bounded(now_ms, now_ms - 24 * HOUR_MS),
        "today" => return analytics_bounded(now_ms, day_start_of(tz, now_ms)),
        "month" => {
            let (year, month, _) = local_civil(tz, now_ms);
            return analytics_bounded(now_ms, tz.day_start_ms(year, month, 1));
        }
        "7d" => return analytics_bounded(now_ms, now_ms - 7 * DAY_MS),
        "30d" => return analytics_bounded(now_ms, now_ms - 30 * DAY_MS),
        "60d" => return analytics_bounded(now_ms, now_ms - 60 * DAY_MS),
        "all" => {
            return AnalyticsWindow {
                cutoff_ms: None,
                hours: 0,
            };
        }
        _ => {}
    }
    if let Some(n) = analytics_count(&raw, 'd') {
        return analytics_bounded(now_ms, now_ms.saturating_sub(n.saturating_mul(DAY_MS)));
    }
    if let Some(n) = analytics_count(&raw, 'h') {
        return analytics_bounded(now_ms, now_ms.saturating_sub(n.saturating_mul(HOUR_MS)));
    }
    analytics_bounded(now_ms, now_ms - 24 * HOUR_MS)
}

/// Local calendar arithmetic (`time.AddDate(0, 0, -days)`):
/// the same local time-of-day `days` calendar days earlier.
fn add_local_days(tz: &Tz, ts_ms: i64, days: i64) -> i64 {
    let (year, month, day) = local_civil(tz, ts_ms);
    let start = tz.day_start_ms(year, month, day);
    let time_of_day = ts_ms - start;
    let (y, m, d) = civil_from_days(days_from_civil(year, month, day) + days);
    tz.day_start_ms(y, m, d) + time_of_day
}

// ---------- GET /api/usage/stats ----------

#[derive(Default, Clone)]
struct Bucket {
    requests: i64,
    errors: i64,
    prompt_tokens: i64,
    completion_tokens: i64,
    cached_tokens: i64,
    cost: f64,
    last_used_ms: Option<i64>,
}

impl Bucket {
    fn add_success(&mut self, event: &Event) {
        self.requests += 1;
        self.prompt_tokens += event.input_tokens;
        self.completion_tokens += event.output_tokens;
        self.cached_tokens += cached_of(event);
        self.cost += event.cost;
        self.last_used_ms = Some(
            self.last_used_ms
                .map_or(event.timestamp, |last| last.max(event.timestamp)),
        );
    }
}

/// The five breakdown maps plus the error total, folded the
/// way the Go handler folds its window.
#[derive(Default)]
struct StatsFold {
    by_provider: BTreeMap<String, Bucket>,
    by_model: BTreeMap<String, (String, String, Bucket)>,
    by_account: BTreeMap<String, (String, String, String, String, Bucket)>,
    by_api_key: BTreeMap<String, (String, String, String, String, String, Bucket)>,
    by_endpoint: BTreeMap<String, (String, String, String, Bucket)>,
    /// Daily byAccount label model per (UTC day, connection):
    /// the stored day row names its first success model, and
    /// the handler folds day rows by that label.
    daily_account_labels: BTreeMap<(i64, String), String>,
    total_errors: i64,
}

fn model_key(model: &str, provider: &str) -> String {
    if provider.is_empty() {
        model.to_string()
    } else {
        format!("{model} ({provider})")
    }
}

/// Fold one success event into every breakdown (the raw fold
/// and the daily success writer agree on these buckets, except
/// the daily byAccount bucket is keyed by connection alone —
/// see `fold_daily`).
#[allow(clippy::too_many_lines)] // five breakdown folds
fn fold_success(fold: &mut StatsFold, event: &Event, daily: bool) {
    let provider = provider_of(&event.upstream);
    if !provider.is_empty() {
        fold.by_provider
            .entry(provider.to_string())
            .or_default()
            .add_success(event);
    }
    let key = model_key(&event.model, provider);
    fold.by_model
        .entry(key)
        .or_insert_with(|| (event.model.clone(), provider.to_string(), Bucket::default()))
        .2
        .add_success(event);
    if let Some(connection_id) = connection_of(&event.upstream) {
        let account_name = connection_name(connection_id).unwrap_or(connection_id);
        if daily {
            // The stored day row's byAccount is keyed by
            // connection and names that day's first success
            // model; the handler folds day rows by the label,
            // so different days can split one connection into
            // several buckets. Events fold oldest-first.
            let day = event.timestamp.div_euclid(DAY_MS);
            let label_model = fold
                .daily_account_labels
                .entry((day, connection_id.to_string()))
                .or_insert_with(|| event.model.clone())
                .clone();
            let key = format!("{label_model} ({provider} - {account_name})");
            fold.by_account
                .entry(key)
                .or_insert_with(|| {
                    (
                        label_model,
                        provider.to_string(),
                        connection_id.to_string(),
                        account_name.to_string(),
                        Bucket::default(),
                    )
                })
                .4
                .add_success(event);
        } else {
            let key = format!("{} ({provider} - {account_name})", event.model);
            fold.by_account
                .entry(key)
                .or_insert_with(|| {
                    (
                        event.model.clone(),
                        provider.to_string(),
                        connection_id.to_string(),
                        account_name.to_string(),
                        Bucket::default(),
                    )
                })
                .4
                .add_success(event);
        }
    }
    // Per-client-key bucket (1a-ii): keyed events group by
    // key id with the serve-time name/display snapshot (a
    // deleted key keeps its label); no-key events are the
    // local bucket, byte-identical to the pre-1a-ii shape.
    let (bucket_id, masked, key_name) = if event.api_key_id.is_empty() {
        (
            "local-no-key".to_string(),
            "local-no-key".to_string(),
            "Local (No Key)".to_string(),
        )
    } else {
        (
            event.api_key_id.clone(),
            if event.api_key_display.is_empty() {
                event.api_key_id.clone()
            } else {
                event.api_key_display.clone()
            },
            if event.api_key_name.is_empty() {
                "Deleted key".to_string()
            } else {
                event.api_key_name.clone()
            },
        )
    };
    let key = format!("{bucket_id}|{}|{provider}", event.model);
    fold.by_api_key
        .entry(key)
        .or_insert_with(|| {
            (
                event.model.clone(),
                provider.to_string(),
                masked,
                key_name,
                bucket_id,
                Bucket::default(),
            )
        })
        .5
        .add_success(event);
    let endpoint = endpoint_of(&event.kind);
    if !endpoint.is_empty() {
        let key = format!("{endpoint}|{}|{provider}", event.model);
        fold.by_endpoint
            .entry(key)
            .or_insert_with(|| {
                (
                    endpoint.to_string(),
                    event.model.clone(),
                    provider.to_string(),
                    Bucket::default(),
                )
            })
            .3
            .add_success(event);
    }
}

/// Fold one error event the daily way: `byProvider` and
/// `byModel` requests and errors both increment, nothing else.
fn fold_daily_error(fold: &mut StatsFold, event: &Event) {
    let provider = provider_of(&event.upstream);
    let bucket = fold.by_provider.entry(provider.to_string()).or_default();
    bucket.requests += 1;
    bucket.errors += 1;
    let key = model_key(&event.model, provider);
    let bucket = &mut fold
        .by_model
        .entry(key)
        .or_insert_with(|| (event.model.clone(), provider.to_string(), Bucket::default()))
        .2;
    bucket.requests += 1;
    bucket.errors += 1;
}

fn bucket_json(bucket: &Bucket, daily: bool, with_errors: bool) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("requests".to_string(), json!(bucket.requests));
    if with_errors {
        // `errors,omitempty` under encoding/json/v2 does not
        // drop a zero int; the field is always present.
        out.insert("errors".to_string(), json!(bucket.errors));
    }
    out.insert("promptTokens".to_string(), json!(bucket.prompt_tokens));
    out.insert(
        "completionTokens".to_string(),
        json!(bucket.completion_tokens),
    );
    out.insert("cachedTokens".to_string(), json!(bucket.cached_tokens));
    out.insert("cost".to_string(), num(bucket.cost));
    if !daily && let Some(last) = bucket.last_used_ms {
        out.insert("lastUsed".to_string(), json!(rfc3339_s(last)));
    }
    out
}

/// Per-model average throughput (`GetModelTPSSince` over the
/// success detail rows): output tokens over duration, rounded
/// to one decimal, keyed by `model (provider)` and by model.
fn model_tps(events: &[Event], cutoff_ms: i64) -> HashMap<String, f64> {
    let mut sums: HashMap<String, (i64, i64)> = HashMap::new();
    for event in events
        .iter()
        .filter(|e| is_ok(e) && e.timestamp >= cutoff_ms)
    {
        if event.duration_ms <= 0 || event.output_tokens <= 0 {
            continue;
        }
        let provider = provider_of(&event.upstream);
        for key in [event.model.clone(), model_key(&event.model, provider)] {
            let entry = sums.entry(key).or_default();
            entry.0 += event.output_tokens;
            entry.1 += event.duration_ms;
        }
    }
    sums.into_iter()
        .filter(|(_, (tokens, duration))| *tokens > 0 && *duration > 0)
        .map(|(key, (tokens, duration))| {
            #[allow(clippy::cast_precision_loss)]
            let tps = round1(tokens as f64 / (duration as f64 / 1000.0));
            (key, tps)
        })
        .collect()
}

/// Recent requests for the stats body: the 60 newest success
/// rows, zero-token rows skipped, deduped on
/// model|provider|tokens|status|minute, capped at 20. `null`
/// when none survive (the Go slice stays nil).
fn stats_recent(events: &[Event]) -> Value {
    let mut successes: Vec<&Event> = events.iter().filter(|e| is_ok(e)).collect();
    successes.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then(b.id.cmp(&a.id)));
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out: Vec<Value> = Vec::new();
    for event in successes.into_iter().take(60) {
        if event.input_tokens == 0 && event.output_tokens == 0 {
            continue;
        }
        let provider = provider_of(&event.upstream);
        let timestamp = rfc3339_s(event.timestamp);
        let key = format!(
            "{}|{provider}|{}|{}|ok|{}",
            event.model,
            event.input_tokens,
            event.output_tokens,
            &timestamp[..16]
        );
        if !seen.insert(key) {
            continue;
        }
        out.push(json!({
            "timestamp": timestamp,
            "model": event.model,
            "provider": provider,
            "promptTokens": event.input_tokens,
            "completionTokens": event.output_tokens,
            "cachedTokens": cached_of(event),
            "status": "ok",
            "latencyMs": 0,
        }));
        if out.len() >= 20 {
            break;
        }
    }
    Value::Array(out)
}

/// Active/pending/error-provider state shared by the stats
/// body and the stream payload (`usagetracker.StreamPayload`
/// minus its recent ring).
fn active_state(in_flight: &[InFlight], events: &[Event], now_ms: i64) -> (Value, Value, String) {
    // Group by (connection, model key) as the tracker does.
    #[allow(clippy::type_complexity)]
    let mut by_account: BTreeMap<String, BTreeMap<String, (String, String, String, i64)>> =
        BTreeMap::new();
    let mut pending_by_model: BTreeMap<String, i64> = BTreeMap::new();
    for flight in in_flight {
        let provider = provider_of(&flight.upstream);
        let model_key = if provider.is_empty() {
            flight.model.clone()
        } else {
            format!("{} ({provider})", flight.model)
        };
        *pending_by_model.entry(model_key.clone()).or_default() += 1;
        let connection_id = connection_of(&flight.upstream).unwrap_or("__direct__");
        let entry = by_account
            .entry(connection_id.to_string())
            .or_default()
            .entry(model_key)
            .or_insert_with(|| {
                (
                    flight.model.clone(),
                    // The tracker reports an empty provider as
                    // "unknown" in active rows (pending keys
                    // still use the bare model).
                    if provider.is_empty() {
                        "unknown".to_string()
                    } else {
                        provider.to_string()
                    },
                    flight.requested_model.clone(),
                    0,
                )
            });
        // The tracker's requested-by-key map is overwritten by
        // each new pending request: last write wins.
        entry.2.clone_from(&flight.requested_model);
        entry.3 += 1;
    }
    let mut active: Vec<Value> = Vec::new();
    let mut pending_by_account = Map::new();
    for (connection_id, models) in &by_account {
        let account = if connection_id == "__direct__" {
            "Public / Direct".to_string()
        } else {
            connection_name(connection_id)
                .map_or_else(|| format!("Account {connection_id}"), str::to_string)
        };
        let mut inner = Map::new();
        for (model_key, (model, provider, requested, count)) in models {
            inner.insert(model_key.clone(), json!(count));
            let mut item = Map::new();
            item.insert("model".to_string(), json!(model));
            item.insert("provider".to_string(), json!(provider));
            item.insert("account".to_string(), json!(account));
            item.insert("count".to_string(), json!(count));
            if !requested.is_empty() {
                item.insert("requestedModel".to_string(), json!(requested));
            }
            active.push(Value::Object(item));
        }
        pending_by_account.insert(connection_id.clone(), Value::Object(inner));
    }
    let pending = json!({
        "byModel": pending_by_model,
        "byAccount": pending_by_account,
    });
    // The tracker reports the last error's provider for 10s.
    let error_provider = events
        .iter()
        .filter(|e| !is_ok(e) && now_ms - e.timestamp < 10_000)
        .max_by(|a, b| a.timestamp.cmp(&b.timestamp).then(a.id.cmp(&b.id)))
        .map_or_else(String::new, |e| provider_of(&e.upstream).to_string());
    let active = Value::Array(active);
    (active, pending, error_provider)
}

/// `GET /api/usage/stats?period=&views=`.
#[allow(clippy::too_many_lines)]
pub fn usage_stats_view(
    events: &[Event],
    in_flight: &[InFlight],
    period: &str,
    views: Option<&str>,
    now_ms: i64,
    tz: &Tz,
) -> Value {
    let views = parse_views(views);
    let window = resolve_stats_window(period, now_ms, tz);
    let mut fold = StatsFold::default();
    let (daily, tps_cutoff, total_tokens_saved) = match window {
        StatsWindow::Since(since_ms) => {
            // The history cutoff is formatted at second
            // precision; the error count at millisecond.
            let history_since = since_ms.div_euclid(1000) * 1000;
            let mut ordered: Vec<&Event> = events
                .iter()
                .filter(|e| e.timestamp >= history_since)
                .collect();
            ordered.sort_by(|a, b| a.timestamp.cmp(&b.timestamp).then(a.id.cmp(&b.id)));
            for event in ordered {
                if is_ok(event) {
                    fold_success(&mut fold, event, false);
                }
            }
            fold.total_errors = i64::try_from(
                events
                    .iter()
                    .filter(|e| !is_ok(e) && e.timestamp >= since_ms)
                    .count(),
            )
            .unwrap_or(i64::MAX);
            let saved: i64 = events
                .iter()
                .filter(|e| e.timestamp >= history_since)
                .map(|e| e.tokens_saved)
                .sum();
            (false, since_ms, saved)
        }
        StatsWindow::Daily(days) => {
            // The most recent `days` UTC day-rows with data.
            let mut day_keys: Vec<String> =
                events.iter().map(|e| utc_day_key(e.timestamp)).collect();
            day_keys.sort();
            day_keys.dedup();
            let keep: BTreeSet<String> = day_keys
                .into_iter()
                .rev()
                .take(usize::try_from(days).unwrap_or(usize::MAX))
                .collect();
            let mut ordered: Vec<&Event> = events
                .iter()
                .filter(|e| keep.contains(&utc_day_key(e.timestamp)))
                .collect();
            ordered.sort_by(|a, b| a.timestamp.cmp(&b.timestamp).then(a.id.cmp(&b.id)));
            for event in ordered {
                if is_ok(event) {
                    fold_success(&mut fold, event, true);
                } else {
                    fold_daily_error(&mut fold, event);
                }
            }
            fold.total_errors = fold.by_provider.values().map(|b| b.errors).sum();
            let saved: i64 = events
                .iter()
                .filter(|e| keep.contains(&utc_day_key(e.timestamp)))
                .map(|e| e.tokens_saved)
                .sum();
            (true, add_local_days(tz, now_ms, -days), saved)
        }
    };

    let by_provider: Map<String, Value> = fold
        .by_provider
        .iter()
        .map(|(provider, bucket)| {
            (
                provider.clone(),
                Value::Object(bucket_json(bucket, daily, true)),
            )
        })
        .collect();

    let tps = if views.model && !fold.by_model.is_empty() {
        model_tps(events, tps_cutoff)
    } else {
        HashMap::new()
    };
    let by_model: Map<String, Value> = if views.model {
        fold.by_model
            .iter()
            .map(|(key, (raw_model, provider, bucket))| {
                let mut item = bucket_json(bucket, daily, false);
                // Daily buckets carry an empty lastUsed string;
                // raw buckets carry the timestamp (bucket_json
                // already inserted it, after cost).
                let last_used = item.remove("lastUsed").unwrap_or_else(|| json!(""));
                item.insert("rawModel".to_string(), json!(raw_model));
                item.insert("provider".to_string(), json!(provider));
                item.insert("lastUsed".to_string(), last_used);
                if let Some(speed) = tps.get(key).or_else(|| tps.get(raw_model))
                    && *speed > 0.0
                {
                    item.insert("avgTps".to_string(), num(*speed));
                    item.insert("avgSpeed".to_string(), num(*speed));
                }
                (key.clone(), Value::Object(item))
            })
            .collect()
    } else {
        Map::new()
    };

    let by_account: Map<String, Value> = if views.account {
        fold.by_account
            .values()
            .map(
                |(raw_model, provider, connection_id, account_name, bucket)| {
                    let mut item = bucket_json(bucket, daily, false);
                    let last_used = item.remove("lastUsed").unwrap_or_else(|| json!(""));
                    item.insert("rawModel".to_string(), json!(raw_model));
                    item.insert("provider".to_string(), json!(provider));
                    item.insert("connectionId".to_string(), json!(connection_id));
                    item.insert("accountName".to_string(), json!(account_name));
                    item.insert("lastUsed".to_string(), last_used);
                    (
                        format!("{raw_model} ({provider} - {account_name})"),
                        Value::Object(item),
                    )
                },
            )
            .collect()
    } else {
        Map::new()
    };

    let by_api_key: Map<String, Value> = if views.api_key {
        fold.by_api_key
            .iter()
            .map(
                |(key, (raw_model, provider, masked, key_name, bucket_id, bucket))| {
                    let mut item = bucket_json(bucket, daily, false);
                    let last_used = item.remove("lastUsed").unwrap_or_else(|| json!(""));
                    item.insert("rawModel".to_string(), json!(raw_model));
                    item.insert("provider".to_string(), json!(provider));
                    item.insert("apiKeyMasked".to_string(), json!(masked));
                    item.insert("keyName".to_string(), json!(key_name));
                    item.insert("apiKeyKey".to_string(), json!(bucket_id));
                    item.insert("lastUsed".to_string(), last_used);
                    (key.clone(), Value::Object(item))
                },
            )
            .collect()
    } else {
        Map::new()
    };

    let by_endpoint: Map<String, Value> = if views.endpoint {
        fold.by_endpoint
            .iter()
            .map(|(key, (endpoint, raw_model, provider, bucket))| {
                let mut item = bucket_json(bucket, daily, false);
                let last_used = item.remove("lastUsed").unwrap_or_else(|| json!(""));
                item.insert("endpoint".to_string(), json!(endpoint));
                item.insert("rawModel".to_string(), json!(raw_model));
                item.insert("provider".to_string(), json!(provider));
                item.insert("lastUsed".to_string(), last_used);
                (key.clone(), Value::Object(item))
            })
            .collect()
    } else {
        Map::new()
    };

    // Totals are summed from byProvider (`applyUsageStatsTotals`).
    let successful: i64 = fold.by_provider.values().map(|b| b.requests).sum();
    let total_requests = successful + fold.total_errors;
    let success_rate = if total_requests > 0 {
        #[allow(clippy::cast_precision_loss)]
        let rate = (successful as f64 / total_requests as f64 * 1000.0).round() / 10.0;
        num(rate)
    } else {
        Value::Null
    };
    let (active, pending, error_provider) = active_state(in_flight, events, now_ms);
    let mut view = json!({
        "totalRequests": total_requests,
        "totalErrors": fold.total_errors,
        "successRate": success_rate,
        "totalPromptTokens": fold.by_provider.values().map(|b| b.prompt_tokens).sum::<i64>(),
        "totalCompletionTokens": fold.by_provider.values().map(|b| b.completion_tokens).sum::<i64>(),
        "totalCachedTokens": fold.by_provider.values().map(|b| b.cached_tokens).sum::<i64>(),
        "totalCost": num(fold.by_provider.values().map(|b| b.cost).sum()),
        "byProvider": by_provider,
        "byModel": by_model,
        "byAccount": by_account,
        "byApiKey": by_api_key,
        "byEndpoint": by_endpoint,
        "activeRequests": active,
        "recentRequests": stats_recent(events),
        "errorProvider": error_provider,
        "pending": pending,
    });
    if total_tokens_saved > 0 {
        view["totalTokensSaved"] = json!(total_tokens_saved);
    }
    view
}

// ---------- GET /api/usage/chart ----------

const CODENAME_FAMILIES: [(&str, &str); 11] = [
    ("qmodel", "qwen"),
    ("qfmodel", "qwen"),
    ("qwq", "qwen"),
    ("dmodel", "deepseek"),
    ("dfmodel", "deepseek"),
    ("kmodel", "kimi"),
    ("gmodel", "glm"),
    ("gfm", "glm"),
    ("mmodel", "minimax"),
    ("ultimate", "claude"),
    ("performance", "claude"),
];

fn has_hex_prefix(s: &str, n: usize) -> bool {
    let mut count = 0;
    for c in s.chars() {
        if count == n {
            return true;
        }
        if !c.is_ascii_hexdigit() || c.is_ascii_uppercase() {
            // Go checks the lowercased string for [0-9a-f].
            if !(c.is_ascii_digit() || ('a'..='f').contains(&c)) {
                return false;
            }
        }
        count += 1;
    }
    count == n
}

fn trim_trailing_version(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut i = bytes.len();
    while i > 0 && (bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b'.') {
        i -= 1;
    }
    if i == 0 { s } else { &s[..i] }
}

/// `modelFamilyName`: strip the provider prefix, fold known
/// codenames, drop a trailing version run from the first
/// hyphen segment, classify uuid-like prefixes as `other`.
fn model_family_name(model: &str) -> String {
    let raw = model.trim();
    if raw.is_empty() {
        return "unknown".to_string();
    }
    let raw = raw.rsplit('/').next().unwrap_or(raw);
    let lower = raw.to_lowercase();
    if has_hex_prefix(&lower, 8) {
        return "other".to_string();
    }
    for (name, family) in CODENAME_FAMILIES {
        if lower.starts_with(name) {
            return family.to_string();
        }
    }
    let first = lower.split('-').next().unwrap_or("");
    if first.is_empty() {
        return "other".to_string();
    }
    let stripped = trim_trailing_version(first);
    let stripped = if stripped.is_empty() { first } else { stripped };
    if stripped == "stepaudio" {
        return "step".to_string();
    }
    stripped.to_string()
}

struct ChartBucket {
    label: String,
    tokens: i64,
    cost: f64,
    by_model: BTreeMap<String, i64>,
}

impl ChartBucket {
    fn new(label: String) -> Self {
        Self {
            label,
            tokens: 0,
            cost: 0.0,
            by_model: BTreeMap::new(),
        }
    }

    fn add(&mut self, event: &Event) {
        let tokens = event.input_tokens + event.output_tokens;
        self.tokens += tokens;
        self.cost += event.cost;
        if tokens != 0 {
            *self
                .by_model
                .entry(model_family_name(&event.model))
                .or_default() += tokens;
        }
    }
}

/// `finalizeChartBuckets`: keep the top 7 families by period
/// total, fold the rest into `other`. Go sorts with unstable
/// `sort.Slice`, so ties are unspecified there; ties break by
/// family name here for a stable legend.
fn finalize_chart_buckets(buckets: &mut [ChartBucket]) {
    let mut totals: BTreeMap<String, i64> = BTreeMap::new();
    for bucket in buckets.iter() {
        for (family, tokens) in &bucket.by_model {
            *totals.entry(family.clone()).or_default() += tokens;
        }
    }
    let mut ranked: Vec<(String, i64)> = totals.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let top: BTreeSet<String> = ranked
        .into_iter()
        .take(7)
        .map(|(family, _)| family)
        .collect();
    for bucket in buckets {
        let mut merged: BTreeMap<String, i64> = BTreeMap::new();
        for (family, tokens) in std::mem::take(&mut bucket.by_model) {
            let key = if top.contains(&family) {
                family
            } else {
                "other".to_string()
            };
            *merged.entry(key).or_default() += tokens;
        }
        bucket.by_model = merged;
    }
}

enum ChartKind {
    Today,
    Hourly(i64),
    Month,
    Daily(i64),
    All,
}

/// `parseChartPeriod`: anything unrecognized falls back to 7d.
fn parse_chart_period(raw: &str) -> ChartKind {
    match raw {
        "today" => return ChartKind::Today,
        "24h" => return ChartKind::Hourly(24),
        "all" => return ChartKind::All,
        "month" => return ChartKind::Month,
        "30d" => return ChartKind::Daily(30),
        "60d" => return ChartKind::Daily(60),
        _ => {}
    }
    if let Some(n) = period_count(raw, 'd') {
        return ChartKind::Daily(n.min(ALL_USAGE_DAYS));
    }
    if let Some(n) = period_count(raw, 'h') {
        return ChartKind::Hourly(n.min(168));
    }
    ChartKind::Daily(7)
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn hourly_buckets(events: &[Event], start_ms: i64, count: i64, tz: &Tz) -> Vec<ChartBucket> {
    let count_usize = usize::try_from(count).unwrap_or(0);
    let mut buckets: Vec<ChartBucket> = (0..count)
        .map(|i| {
            let at = start_ms + i * HOUR_MS;
            let local_ms = at + tz.offset_at(at) * 1000;
            let day_ms = local_ms.rem_euclid(DAY_MS);
            ChartBucket::new(format!(
                "{:02}:{:02}",
                day_ms / HOUR_MS,
                (day_ms / 60_000) % 60
            ))
        })
        .collect();
    for event in events.iter().filter(|e| is_ok(e)) {
        let idx = (event.timestamp - start_ms).div_euclid(HOUR_MS);
        if idx >= 0
            && let Some(bucket) = buckets.get_mut(usize::try_from(idx).unwrap_or(usize::MAX))
        {
            bucket.add(event);
        }
    }
    debug_assert_eq!(buckets.len(), count_usize);
    buckets
}

/// Daily buckets on the UTC calendar ending today (the daily
/// rollup is UTC-keyed), `count` of them.
fn daily_buckets(events: &[Event], now_ms: i64, count: i64) -> Vec<ChartBucket> {
    let today = now_ms.div_euclid(DAY_MS);
    let first = today - (count - 1);
    let mut buckets: Vec<ChartBucket> = (0..count)
        .map(|i| {
            let (_, month, day) = civil_from_days(first + i);
            ChartBucket::new(format!(
                "{} {day}",
                MONTHS[usize::try_from(month - 1).unwrap_or(0)]
            ))
        })
        .collect();
    for event in events.iter().filter(|e| is_ok(e)) {
        let idx = event.timestamp.div_euclid(DAY_MS) - first;
        if idx >= 0
            && let Some(bucket) = buckets.get_mut(usize::try_from(idx).unwrap_or(usize::MAX))
        {
            bucket.add(event);
        }
    }
    buckets
}

/// `GET /api/usage/chart?period=`. An empty `all` window is
/// `[]`; fixed windows always
/// return their full bucket count, zero buckets included.
pub fn usage_chart_view(events: &[Event], period: &str, now_ms: i64, tz: &Tz) -> Value {
    let mut buckets = match parse_chart_period(period) {
        ChartKind::Today => hourly_buckets(events, day_start_of(tz, now_ms), 24, tz),
        ChartKind::Hourly(count) => hourly_buckets(events, now_ms - count * HOUR_MS, count, tz),
        // One bucket per day elapsed in the local calendar
        // month, on the UTC bucket calendar.
        ChartKind::Month => daily_buckets(events, now_ms, i64::from(local_civil(tz, now_ms).2)),
        ChartKind::Daily(count) => daily_buckets(events, now_ms, count),
        ChartKind::All => {
            let Some(earliest) = events.iter().map(|e| e.timestamp.div_euclid(DAY_MS)).min() else {
                return json!([]);
            };
            let count = (now_ms.div_euclid(DAY_MS) - earliest + 1).max(1);
            daily_buckets(events, now_ms, count)
        }
    };
    finalize_chart_buckets(&mut buckets);
    Value::Array(
        buckets
            .into_iter()
            .map(|bucket| {
                json!({
                    "label": bucket.label,
                    "tokens": bucket.tokens,
                    "cost": num(bucket.cost),
                    "byModel": bucket.by_model,
                })
            })
            .collect(),
    )
}

// ---------- GET /api/usage/dashboard ----------

#[derive(Default)]
struct PerfAgg {
    sum: i64,
    count: i64,
    tokens_sum: i64,
    duration_sum: i64,
}

impl PerfAgg {
    /// `foldPerf` with no TTFT sample (activity events carry
    /// only total duration): latency is the total, speed is
    /// output tokens over the total.
    fn fold(&mut self, event: &Event) {
        if event.duration_ms <= 0 {
            return;
        }
        self.sum += event.duration_ms;
        self.count += 1;
        if event.output_tokens <= 0 {
            return;
        }
        let duration = event.duration_ms;
        if duration >= 50 {
            self.tokens_sum += event.output_tokens;
            self.duration_sum += duration;
        }
    }

    fn avg_latency(&self) -> Option<i64> {
        (self.count > 0).then(|| self.sum / self.count)
    }

    fn avg_speed(&self) -> Option<f64> {
        if self.duration_sum == 0 || self.tokens_sum == 0 {
            return None;
        }
        #[allow(clippy::cast_precision_loss)]
        Some(round1(
            self.tokens_sum as f64 / (self.duration_sum as f64 / 1000.0),
        ))
    }
}

fn latency_score(avg_ms: i64) -> i64 {
    if avg_ms < 2000 {
        100
    } else if avg_ms < 5000 {
        80
    } else if avg_ms < 10_000 {
        60
    } else if avg_ms < 20_000 {
        40
    } else {
        20
    }
}

fn speed_score(tps: f64) -> i64 {
    if tps >= 80.0 {
        100
    } else if tps >= 50.0 {
        80
    } else if tps >= 25.0 {
        60
    } else if tps >= 10.0 {
        40
    } else {
        20
    }
}

/// `computeScore`: success 60%, latency 20%, speed 20%; a
/// missing axis takes a neutral 50.
fn compute_score(success_rate: f64, latency: Option<i64>, speed: Option<i64>) -> i64 {
    let ls = latency.unwrap_or(50);
    let ss = speed.unwrap_or(50);
    #[allow(clippy::cast_precision_loss)]
    let score = (success_rate * 0.6 + ls as f64 * 0.2 + ss as f64 * 0.2).round();
    #[allow(clippy::cast_possible_truncation)]
    {
        score as i64
    }
}

#[derive(Default, Clone)]
struct GroupRow {
    provider: String,
    model: String,
    requests: i64,
    errors: i64,
    prompt_tokens: i64,
    completion_tokens: i64,
    cost: f64,
    last_used_ms: Option<i64>,
}

/// `buildDashboardNodes`: rows under `min_requests` drop out,
/// unscored rows (no latency sample) sort last.
fn dashboard_nodes(
    rows: &[GroupRow],
    perf: &HashMap<String, PerfAgg>,
    min_requests: i64,
    as_model: bool,
) -> Value {
    let mut scored: Vec<(i64, Value)> = Vec::new();
    for row in rows.iter().filter(|row| row.requests >= min_requests) {
        let key = if as_model {
            format!("{}|{}", row.provider, row.model)
        } else {
            row.provider.clone()
        };
        #[allow(clippy::cast_precision_loss)]
        let success_rate = if row.requests > 0 {
            round1((row.requests - row.errors) as f64 / row.requests as f64 * 100.0)
        } else {
            0.0
        };
        let agg = perf.get(&key);
        let avg_latency = agg.and_then(PerfAgg::avg_latency);
        let avg_speed = agg.and_then(PerfAgg::avg_speed);
        let score = avg_latency.map(|latency| {
            compute_score(
                success_rate,
                Some(latency_score(latency)),
                avg_speed.map(speed_score),
            )
        });
        let mut item = Map::new();
        if as_model {
            item.insert("model".to_string(), json!(row.model));
        } else {
            item.insert("name".to_string(), json!(row.provider));
        }
        item.insert("provider".to_string(), json!(row.provider));
        item.insert("requests".to_string(), json!(row.requests));
        item.insert("errors".to_string(), json!(row.errors));
        item.insert("successRate".to_string(), num(success_rate));
        item.insert(
            "avgLatencyMs".to_string(),
            avg_latency.map_or(Value::Null, |v| json!(v)),
        );
        // No TTFT is recorded here, so no TTFT average exists.
        item.insert("avgTtftMs".to_string(), Value::Null);
        item.insert("avgSpeed".to_string(), avg_speed.map_or(Value::Null, num));
        item.insert("hasPerfData".to_string(), json!(avg_latency.is_some()));
        item.insert("score".to_string(), score.map_or(Value::Null, |v| json!(v)));
        item.insert("promptTokens".to_string(), json!(row.prompt_tokens));
        item.insert("completionTokens".to_string(), json!(row.completion_tokens));
        item.insert("cost".to_string(), num(row.cost));
        item.insert(
            "lastUsed".to_string(),
            json!(row.last_used_ms.map_or_else(String::new, rfc3339_s)),
        );
        scored.push((score.unwrap_or(-1), Value::Object(item)));
    }
    // Stable sort by score descending, as in Go.
    scored.sort_by_key(|item| std::cmp::Reverse(item.0));
    Value::Array(scored.into_iter().map(|(_, item)| item).collect())
}

/// `GET /api/usage/dashboard`: trailing-year heatmap, lifetime
/// cards, and trailing-7-day node health.
#[allow(clippy::too_many_lines)]
pub fn usage_dashboard_view(events: &[Event], now_ms: i64, tz: &Tz) -> Value {
    // Daily rows (UTC keys), newest first: requests include
    // errors, tokens are the success tokens.
    #[derive(Default)]
    struct DayRow {
        requests: i64,
        errors: i64,
        prompt_tokens: i64,
        completion_tokens: i64,
        cost: f64,
    }
    let mut days: BTreeMap<String, DayRow> = BTreeMap::new();
    for event in events {
        let row = days.entry(utc_day_key(event.timestamp)).or_default();
        row.requests += 1;
        if is_ok(event) {
            row.prompt_tokens += event.input_tokens;
            row.completion_tokens += event.output_tokens;
            row.cost += event.cost;
        } else {
            row.errors += 1;
        }
    }

    let mut total_requests: i64 = 0;
    let mut total_tokens: i64 = 0;
    let mut total_errors: i64 = 0;
    let mut peak_tokens: i64 = 0;
    let mut peak_date = String::new();
    let mut longest_streak: i64 = 0;
    let mut streak: i64 = 0;
    let mut prev_day: Option<i64> = None;
    let mut active: BTreeSet<i64> = BTreeSet::new();
    for (key, row) in days.iter().rev() {
        let tokens = row.prompt_tokens + row.completion_tokens;
        total_requests += row.requests;
        total_tokens += tokens;
        total_errors += row.errors;
        if tokens > peak_tokens {
            peak_tokens = tokens;
            peak_date.clone_from(key);
        }
        let day_number = {
            let mut parts = key.split('-');
            let year: i64 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(1970);
            let month: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(1);
            let day: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(1);
            days_from_civil(year, month, day)
        };
        if row.requests > 0 {
            active.insert(day_number);
            streak = if prev_day.is_some_and(|prev| prev - day_number == 1) {
                streak + 1
            } else {
                1
            };
            longest_streak = longest_streak.max(streak);
        } else {
            streak = 0;
        }
        prev_day = Some(day_number);
    }
    let today = now_ms.div_euclid(DAY_MS);
    let mut cursor = if active.contains(&today) {
        today
    } else {
        today - 1
    };
    let mut current_streak: i64 = 0;
    while active.contains(&cursor) {
        current_streak += 1;
        cursor -= 1;
    }

    let mut points: Vec<Value> = Vec::new();
    for i in (0..365).rev() {
        let day_number = today - i;
        let (year, month, day) = civil_from_days(day_number);
        let key = format!("{year:04}-{month:02}-{day:02}");
        if let Some(row) = days.get(&key)
            && row.requests > 0
        {
            points.push(json!({
                "date": key,
                "requests": row.requests,
                "tokens": row.prompt_tokens + row.completion_tokens,
                "cost": num(row.cost),
            }));
        }
    }
    let daily = Value::Array(points);

    // Trailing 7 days of success rows, grouped by
    // provider+model; provider rows fold from the model rows.
    let week_ago = add_local_days(tz, now_ms, -6);
    let week_since = week_ago.div_euclid(1000) * 1000;
    let mut model_rows: BTreeMap<(String, String), GroupRow> = BTreeMap::new();
    let mut cache_hit: i64 = 0;
    let mut cache_total: i64 = 0;
    for event in events
        .iter()
        .filter(|e| is_ok(e) && e.timestamp >= week_since)
    {
        let provider = provider_of(&event.upstream).to_string();
        let row = model_rows
            .entry((provider.clone(), event.model.clone()))
            .or_insert_with(|| GroupRow {
                provider,
                model: event.model.clone(),
                ..GroupRow::default()
            });
        row.requests += 1;
        row.prompt_tokens += event.input_tokens;
        row.completion_tokens += event.output_tokens;
        row.cost += event.cost;
        row.last_used_ms = Some(
            row.last_used_ms
                .map_or(event.timestamp, |last| last.max(event.timestamp)),
        );
        // Cache-hit totals (`GetUsageCacheHitTotalsSince` with
        // no cache-creation counter): only rows with both a
        // cached part and a prompt, excluding whole-prompt
        // cache reads.
        let cached = cached_of(event);
        if cached > 0 && event.input_tokens > 0 && cached != event.input_tokens {
            cache_hit += cached;
            cache_total += event.input_tokens.max(cached);
        }
    }
    let model_rows: Vec<GroupRow> = model_rows.into_values().collect();
    let mut provider_rows: Vec<GroupRow> = Vec::new();
    for row in &model_rows {
        if let Some(agg) = provider_rows
            .iter_mut()
            .find(|agg| agg.provider == row.provider)
        {
            agg.requests += row.requests;
            agg.errors += row.errors;
            agg.prompt_tokens += row.prompt_tokens;
            agg.completion_tokens += row.completion_tokens;
            agg.cost += row.cost;
            agg.last_used_ms = match (agg.last_used_ms, row.last_used_ms) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
        } else {
            provider_rows.push(GroupRow {
                model: String::new(),
                ..row.clone()
            });
        }
    }

    // Top model by tokens; ties break on provider, then model.
    let top_model = model_rows
        .iter()
        .max_by(|a, b| {
            let tokens_a = a.prompt_tokens + a.completion_tokens;
            let tokens_b = b.prompt_tokens + b.completion_tokens;
            tokens_a
                .cmp(&tokens_b)
                .then(b.provider.cmp(&a.provider))
                .then(b.model.cmp(&a.model))
        })
        .map_or(Value::Null, |row| {
            let mut item = Map::new();
            item.insert("model".to_string(), json!(row.model));
            if !row.provider.is_empty() {
                item.insert("provider".to_string(), json!(row.provider));
            }
            item.insert(
                "tokens".to_string(),
                json!(row.prompt_tokens + row.completion_tokens),
            );
            Value::Object(item)
        });

    // Perf over every retained detail row (success and error).
    let mut node_perf: HashMap<String, PerfAgg> = HashMap::new();
    let mut model_perf: HashMap<String, PerfAgg> = HashMap::new();
    for event in events {
        let provider = provider_of(&event.upstream);
        node_perf
            .entry(provider.to_string())
            .or_default()
            .fold(event);
        model_perf
            .entry(format!("{provider}|{}", event.model))
            .or_default()
            .fold(event);
    }

    #[allow(clippy::cast_precision_loss)]
    let success_rate = if total_requests > 0 {
        num(round1(
            (total_requests - total_errors) as f64 / total_requests as f64 * 100.0,
        ))
    } else {
        Value::Null
    };
    #[allow(clippy::cast_precision_loss)]
    let cache_hit_rate = if cache_total > 0 {
        num(round1(cache_hit as f64 / cache_total as f64 * 100.0))
    } else {
        Value::Null
    };

    json!({
        "daily": daily,
        "nodes": dashboard_nodes(&provider_rows, &node_perf, 50, false),
        "models": dashboard_nodes(&model_rows, &model_perf, 10, true),
        "lifetime": {
            "totalRequests": total_requests,
            "totalTokens": total_tokens,
            "peakTokens": peak_tokens,
            "peakDate": peak_date,
            "currentStreak": current_streak,
            "longestStreak": longest_streak,
            "topModel": top_model,
            "cacheHitRate": cache_hit_rate,
            "successRate": success_rate,
        },
    })
}

// ---------- GET /api/usage/request-details[/{id}] ----------

/// The detail-row id, in the Go primary-key shape
/// (`<millis>-<model>`).
fn detail_id(event: &Event) -> String {
    format!("{}-{}", event.timestamp, event.model)
}

fn detail_status(event: &Event) -> &'static str {
    if is_ok(event) { "success" } else { "error" }
}

fn detail_account(event: &Event) -> String {
    connection_of(&event.upstream)
        .and_then(connection_name)
        .map_or_else(|| "Default".to_string(), str::to_string)
}

fn detail_tokens(event: &Event) -> Value {
    json!({
        "prompt_tokens": event.input_tokens,
        "completion_tokens": event.output_tokens,
        "cached_tokens": cached_of(event).max(0),
        "cache_creation_input_tokens": event.cache_creation_tokens.unwrap_or(0).max(0),
        "reasoning_tokens": event.reasoning_tokens.unwrap_or(0).max(0),
    })
}

/// `detailsSince`: absent and `all` are unbounded; the rest
/// resolve through the stats period resolver (a daily window
/// starts that many local calendar days back).
fn details_since(raw: &str, now_ms: i64, tz: &Tz) -> Option<i64> {
    if raw.is_empty() || raw == "all" {
        return None;
    }
    match resolve_stats_window(raw, now_ms, tz) {
        StatsWindow::Since(since_ms) => Some(since_ms),
        StatsWindow::Daily(days) => Some(add_local_days(tz, now_ms, -days)),
    }
}

/// `GET /api/usage/request-details?limit=&offset=&period=`.
/// `limit` outside 1..=100 falls back to 50 and a negative or
/// unparseable `offset` to 0, as in the handler. Rows are
/// newest first.
pub fn request_details_view(
    events: &[Event],
    limit: Option<&str>,
    offset: Option<&str>,
    period: &str,
    now_ms: i64,
    tz: &Tz,
) -> Value {
    let limit = limit
        .and_then(|raw| raw.parse::<i64>().ok())
        .filter(|parsed| (1..=100).contains(parsed))
        .unwrap_or(50);
    let offset = offset
        .and_then(|raw| raw.parse::<i64>().ok())
        .filter(|parsed| *parsed >= 0)
        .unwrap_or(0);
    let since = details_since(period, now_ms, tz);
    let mut rows: Vec<&Event> = events
        .iter()
        .filter(|e| since.is_none_or(|since_ms| e.timestamp >= since_ms))
        .collect();
    rows.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then(b.id.cmp(&a.id)));
    let total = rows.len();
    let details: Vec<Value> = rows
        .into_iter()
        .skip(usize::try_from(offset).unwrap_or(usize::MAX))
        .take(usize::try_from(limit).unwrap_or(0))
        .map(|event| {
            let mut item = Map::new();
            item.insert("id".to_string(), json!(detail_id(event)));
            item.insert("timestamp".to_string(), json!(rfc3339_ms(event.timestamp)));
            item.insert("provider".to_string(), json!(provider_of(&event.upstream)));
            item.insert("model".to_string(), json!(event.model));
            if let Some(connection_id) = connection_of(&event.upstream) {
                item.insert("connectionId".to_string(), json!(connection_id));
            }
            item.insert("status".to_string(), json!(detail_status(event)));
            item.insert(
                "latency".to_string(),
                json!({ "ttft": 0, "total": event.duration_ms }),
            );
            item.insert("tokens".to_string(), detail_tokens(event));
            item.insert("account".to_string(), json!(detail_account(event)));
            // `cost,omitempty` under encoding/json/v2 does not
            // drop a zero float; combo and loopWarning are
            // empty strings and omitted.
            item.insert("cost".to_string(), num(event.cost));
            item.insert("protocol".to_string(), json!(protocol_of(&event.kind)));
            Value::Object(item)
        })
        .collect();
    json!({
        "details": details,
        "total": total,
        "limit": limit,
        "offset": offset,
    })
}

/// `GET /api/usage/request-details/{id}`: the full stored
/// payload shape. Activity events carry no bodies, so
/// `request.messages` is empty and `response.content` is the
/// empty string; an error row's message is its finish reason
/// when one was recorded, else the Go fallback text. Unknown
/// ids answer the Go 404 envelope. `id` must already be
/// percent-decoded by the caller.
pub fn request_detail_view(events: &[Event], id: &str) -> (u16, Value) {
    if id.is_empty() {
        return (
            500,
            json!({"error": {
                "message": "get request detail: empty id",
                "type": "server_error",
                "code": "internal_server_error",
            }}),
        );
    }
    let Some(event) = events
        .iter()
        .filter(|e| detail_id(e) == id)
        .max_by(|a, b| a.timestamp.cmp(&b.timestamp).then(a.id.cmp(&b.id)))
    else {
        return (404, usage_error_view(404, "request detail not found"));
    };
    let connection_id = connection_of(&event.upstream).unwrap_or("");
    let conn_name = connection_of(&event.upstream)
        .and_then(connection_name)
        .unwrap_or("");
    let response = if is_ok(event) {
        json!({ "content": "" })
    } else {
        let message = if event.finish_reason.is_empty() {
            "request failed"
        } else {
            &event.finish_reason
        };
        json!({
            "error": message,
            "status": event.status_code.unwrap_or(502),
            "content": "",
        })
    };
    let detail = json!({
        "id": detail_id(event),
        "provider": provider_of(&event.upstream),
        "model": event.model,
        "requestedModel": event.requested_model,
        "connectionId": connection_id,
        "connName": conn_name,
        "connEmail": "",
        "account": detail_account(event),
        "apiKey": "",
        "combo": "",
        "protocol": protocol_of(&event.kind),
        "cacheSource": if cached_of(event) > 0 { "Upstream (Provider)" } else { "None" },
        "status": detail_status(event),
        "timestamp": rfc3339_ms(event.timestamp),
        "startedAt": rfc3339_ms(event.timestamp - event.duration_ms),
        "endedAt": rfc3339_ms(event.timestamp),
        "latency": { "ttft": 0, "total": event.duration_ms },
        "tokens": detail_tokens(event),
        "cost": num(event.cost),
        "request": { "messages": [] },
        "response": response,
    });
    (200, json!({ "detail": detail }))
}

// ---------- GET /api/usage/api-keys ----------

/// `GET /api/usage/api-keys?period=` (Go
/// `HandleGetUsageByAPIKey`): per-client-key buckets over the
/// analytics window, grouped by the event's `apiKeyId`.
/// `live` is the current key table `(id, name, display,
/// active)`; a bucket whose id is no longer live is a deleted
/// key and keeps its serve-time name/display snapshot with
/// `active: false` (Go reports "Deleted key"; the snapshot
/// name is kept here so the bucket stays identifiable — a
/// stated superset). No-key events are Go's "No client key"
/// bucket. Error events count requests+errors with no tokens,
/// matching the daily fold. Sorted by cost, then requests
/// (Go `sortUsageByAPIKey`).
#[allow(clippy::too_many_lines)] // Go item shape
pub fn usage_api_keys_view(
    events: &[Event],
    live: &[(String, String, String, bool)],
    period: &str,
    now_ms: i64,
    tz: &Tz,
) -> Value {
    let window = resolve_analytics_window(period, now_ms, tz);
    let cutoff = window.cutoff_ms.unwrap_or(i64::MIN);
    #[allow(clippy::items_after_statements)]
    #[derive(Default)]
    struct Row {
        name: String,
        display: String,
        bucket: Bucket,
    }
    let mut rows: BTreeMap<String, Row> = BTreeMap::new();
    for event in events.iter().filter(|e| e.timestamp >= cutoff) {
        let row = rows.entry(event.api_key_id.clone()).or_default();
        if row.name.is_empty() && !event.api_key_name.is_empty() {
            row.name.clone_from(&event.api_key_name);
        }
        if row.display.is_empty() && !event.api_key_display.is_empty() {
            row.display.clone_from(&event.api_key_display);
        }
        if is_ok(event) {
            row.bucket.add_success(event);
        } else {
            row.bucket.requests += 1;
            row.bucket.errors += 1;
            row.bucket.last_used_ms = Some(
                row.bucket
                    .last_used_ms
                    .map_or(event.timestamp, |last| last.max(event.timestamp)),
            );
        }
    }
    let mut keys: Vec<Value> = rows
        .into_iter()
        .map(|(id, row)| {
            let live_row = live.iter().find(|(live_id, _, _, _)| *live_id == id);
            let (name, key, display, active) = if id.is_empty() {
                (
                    "No client key".to_string(),
                    "***".to_string(),
                    String::new(),
                    false,
                )
            } else if let Some((_, live_name, live_display, live_active)) = live_row {
                (
                    if live_name.is_empty() {
                        row.name.clone()
                    } else {
                        live_name.clone()
                    },
                    row.display.clone(),
                    live_display.clone(),
                    *live_active,
                )
            } else {
                (
                    if row.name.is_empty() {
                        "Deleted key".to_string()
                    } else {
                        row.name.clone()
                    },
                    row.display.clone(),
                    row.display.clone(),
                    false,
                )
            };
            json!({
                "id": id,
                "name": name,
                "key": key,
                "keyDisplay": display,
                "active": active,
                "requests": row.bucket.requests,
                "errors": row.bucket.errors,
                "promptTokens": row.bucket.prompt_tokens,
                "completionTokens": row.bucket.completion_tokens,
                "cachedTokens": row.bucket.cached_tokens,
                "cost": num(row.bucket.cost),
                "lastUsed": row.bucket.last_used_ms.map_or_else(String::new, rfc3339_s),
            })
        })
        .collect();
    keys.sort_by(|a, b| {
        let cost = |v: &Value| v["cost"].as_f64().unwrap_or(0.0);
        let requests = |v: &Value| v["requests"].as_i64().unwrap_or(0);
        cost(b)
            .partial_cmp(&cost(a))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(requests(b).cmp(&requests(a)))
    });
    let total = |field: &str| -> i64 { keys.iter().filter_map(|k| k[field].as_i64()).sum() };
    json!({
        "period": window.label(period),
        "keys": keys,
        "totals": {
            "requests": total("requests"),
            "errors": total("errors"),
            "promptTokens": total("promptTokens"),
            "completionTokens": total("completionTokens"),
            "cachedTokens": total("cachedTokens"),
            "cost": num(keys.iter().filter_map(|k| k["cost"].as_f64()).sum()),
        },
    })
}

// ---------- GET /api/usage/{connectionId} ----------

/// `GET /api/usage/{connectionId}` for the two synthetic
/// connections. Neither provider has a live quota fetcher in
/// 9router-go (`opencode` free and `kilocode` are not in the
/// dispatch table), so both answer the lock-free fallback
/// `{plan, quotas: {}}`. An empty id is the Go 400 and any
/// other id the Go 404. `force` is accepted by the UI and
/// ignored by the Go handler.
pub fn connection_usage_view(connection_id: &str) -> (u16, Value) {
    match connection_id {
        "" => (400, usage_error_view(400, "missing connectionId")),
        "opencode" | "kilocode" => (200, json!({ "plan": connection_id, "quotas": {} })),
        _ => (404, usage_error_view(404, "connection not found")),
    }
}

// ---------- GET /api/usage/stream (payload) ----------

/// One SSE `data:` payload for `GET /api/usage/stream`
/// (`usagetracker.StreamPayload`): active requests, the
/// recent-completions ring (50 newest, zero-token rows
/// skipped, deduped on model|provider|tokens|minute, capped
/// at 20), the recent error provider, and pending counts.
/// The caller owns the SSE framing (`data: <json>\n\n`, a
/// `: ping` comment every 25s) and when to re-send.
pub fn usage_stream_payload(events: &[Event], in_flight: &[InFlight], now_ms: i64) -> Value {
    let (active, pending, error_provider) = active_state(in_flight, events, now_ms);
    let mut ordered: Vec<&Event> = events.iter().collect();
    ordered.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then(b.id.cmp(&a.id)));
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut recent: Vec<Value> = Vec::new();
    for event in ordered.into_iter().take(50) {
        if event.input_tokens == 0 && event.output_tokens == 0 {
            continue;
        }
        let provider = provider_of(&event.upstream);
        let timestamp = rfc3339_s(event.timestamp);
        let key = format!(
            "{}|{provider}|{}|{}|{}",
            event.model,
            event.input_tokens,
            event.output_tokens,
            &timestamp[..16]
        );
        if !seen.insert(key) {
            continue;
        }
        let mut item = Map::new();
        item.insert("timestamp".to_string(), json!(timestamp));
        item.insert("model".to_string(), json!(event.model));
        item.insert("provider".to_string(), json!(provider));
        item.insert("promptTokens".to_string(), json!(event.input_tokens));
        item.insert("completionTokens".to_string(), json!(event.output_tokens));
        item.insert("cachedTokens".to_string(), json!(cached_of(event)));
        item.insert(
            "status".to_string(),
            json!(if is_ok(event) { "ok" } else { "error" }),
        );
        if !event.requested_model.is_empty() {
            item.insert("requestedModel".to_string(), json!(event.requested_model));
        }
        item.insert("latencyMs".to_string(), json!(event.duration_ms));
        item.insert("requestId".to_string(), json!(detail_id(event)));
        recent.push(Value::Object(item));
        if recent.len() >= 20 {
            break;
        }
    }
    json!({
        "activeRequests": active,
        "recentRequests": recent,
        "errorProvider": error_provider,
        "pending": pending,
    })
}

// ---------- cache / compression empty states ----------

/// `GET /api/cache?period=&since=&trendHours=`: no semantic
/// cache and no prompt-cache ledger here, so the recorded
/// empty shape. The window name resolves exactly as the
/// handler resolves it (`period`, then `since`, then
/// `trendHours` capped at 720, default 24h) and echoes as
/// `promptCache.period`; `lastUpdated` is the read instant.
pub fn cache_stats_view(
    period: Option<&str>,
    since: Option<&str>,
    trend_hours: Option<&str>,
    now_ms: i64,
    tz: &Tz,
) -> Value {
    let raw = match period.filter(|raw| !raw.is_empty()) {
        Some(raw) => raw.to_string(),
        None => {
            if let Some(raw) = since.filter(|raw| !raw.is_empty()) {
                raw.to_string()
            } else {
                let hours = trend_hours
                    .and_then(|raw| raw.parse::<i64>().ok())
                    .filter(|hours| *hours > 0)
                    .map_or(24, |hours| hours.min(720));
                format!("{hours}h")
            }
        }
    };
    let window = resolve_analytics_window(&raw, now_ms, tz);
    json!({
        "semanticCache": {
            "memoryEntries": 0,
            "dbEntries": 0,
            "hits": 0,
            "misses": 0,
            "hitRate": "0.0",
            "tokensSaved": 0,
        },
        "promptCache": {
            "totalRequests": 0,
            "requestsWithCacheControl": 0,
            "totalInputTokens": 0,
            "totalCachedTokens": 0,
            "totalCacheCreationTokens": 0,
            "tokensSaved": 0,
            "estimatedCostSaved": 0,
            "byProvider": {},
            "byModel": {},
            "lastUpdated": rfc3339_s(now_ms),
            "period": window.label(&raw),
            "truncatedProviders": 0,
            "truncatedModels": 0,
        },
        "trend": [],
        "idempotency": { "activeKeys": 0, "windowMs": 5000 },
        "config": { "semanticCacheEnabled": false },
    })
}

/// `GET /api/cache/entries?page=&limit=&search=&model=&sortBy=&sortOrder=`:
/// the empty page, with the handler's page/limit defaults
/// (page below 1 is 1, limit below 1 is 20, totalPages at
/// least 1). The filter parameters cannot match anything.
pub fn cache_entries_view(page: Option<&str>, limit: Option<&str>) -> Value {
    let page = page
        .and_then(|raw| raw.parse::<i64>().ok())
        .filter(|page| *page >= 1)
        .unwrap_or(1);
    let limit = limit
        .and_then(|raw| raw.parse::<i64>().ok())
        .filter(|limit| *limit >= 1)
        .unwrap_or(20);
    json!({
        // A nil entry slice marshals as null, not [].
        "entries": [],
        "pagination": {
            "page": page,
            "limit": limit,
            "total": 0,
            "totalPages": 1,
        },
    })
}

/// `GET /api/analytics/compression?period=&since=`: RTK
/// savings aggregated from activity events (Go
/// `compressionAnalytics` summary formulas over its rows;
/// here the activity event is the row, recorded once per
/// request on the main/judge leg so fusion cannot double
/// count). Scope is RTK only — caveman input compression is
/// unmeasured in Go too, and dedup/compact/headroom are not
/// implemented here. Counts only: no sample/content stored.
/// Empty window serves the recorded empty shape unchanged
/// (incl. `avgDurationMs: 25`); `byRtkCategory` is omitted
/// when empty (Go `omitempty`).
#[allow(clippy::too_many_lines)] // Go summary shape
pub fn compression_analytics_view(
    events: &[Event],
    period: Option<&str>,
    since: Option<&str>,
    now_ms: i64,
    tz: &Tz,
) -> Value {
    let raw = period
        .filter(|raw| !raw.is_empty())
        .or_else(|| since.filter(|raw| !raw.is_empty()))
        .unwrap_or("");
    let window = resolve_analytics_window(raw, now_ms, tz);
    let savers: Vec<&Event> = events
        .iter()
        .filter(|e| e.tokens_saved > 0)
        .filter(|e| window.cutoff_ms.is_none_or(|cutoff| e.timestamp >= cutoff))
        .collect();
    if savers.is_empty() {
        return json!({
            "totalRequests": 0,
            "totalTokensSaved": 0,
            "avgSavingsPct": 0,
            "avgDurationMs": 25,
            "byMode": {},
            "byProvider": {},
            "byModel": {},
            "trend": [],
            "totalSkipped": 0,
            "period": window.label(raw),
            "truncatedProviders": 0,
            "truncatedModels": 0,
            "validationFallbacks": 0,
            "realUsage": {
                "requestsWithReceipts": 0,
                "promptTokens": 0,
                "completionTokens": 0,
                "totalTokens": 0,
                "cacheReadTokens": 0,
                "cacheWriteTokens": 0,
                "estimatedUsdSaved": 0,
                "bySource": {},
            },
            "roiTokensPerMs": 0,
            "topSavers": [],
        });
    }
    let pct = |e: &Event| -> f64 {
        if e.rtk_original_tokens > 0 {
            #[allow(clippy::cast_precision_loss)] // Go float64 estimator parity
            let value = e.tokens_saved as f64 * 100.0 / e.rtk_original_tokens as f64;
            value
        } else {
            0.0
        }
    };
    #[allow(clippy::cast_precision_loss)]
    let count_f = savers.len() as f64;
    let avg_pct = (savers.iter().map(|e| pct(e)).sum::<f64>() / count_f).round();
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let avg_duration =
        (savers.iter().map(|e| e.duration_ms).sum::<i64>() as f64 / count_f).round() as i64;
    let total_saved: i64 = savers.iter().map(|e| e.tokens_saved).sum();

    // byProvider / byModel, Go cap 50 by saved desc.
    let breakdown = |key: &dyn Fn(&Event) -> String| -> (Map<String, Value>, usize, bool) {
        let mut groups: BTreeMap<String, (i64, i64, f64)> = BTreeMap::new();
        for e in &savers {
            let entry = groups.entry(key(e)).or_default();
            entry.0 += 1;
            entry.1 += e.tokens_saved;
            entry.2 += pct(e);
        }
        let truncated = groups.len().saturating_sub(50);
        let mut ranked: Vec<(String, (i64, i64, f64))> = groups.into_iter().collect();
        ranked.sort_by(|a, b| b.1.1.cmp(&a.1.1).then(a.0.cmp(&b.0)));
        ranked.truncate(50);
        let with_pct = ranked.iter().any(|(_, (_, _, p))| *p != 0.0);
        let map = ranked
            .into_iter()
            .map(|(name, (count, saved, pct_sum))| {
                let mut item = Map::new();
                item.insert("count".into(), json!(count));
                item.insert("tokensSaved".into(), json!(saved));
                #[allow(clippy::cast_precision_loss)]
                item.insert(
                    "avgSavingsPct".into(),
                    num((pct_sum / count as f64).round()),
                );
                (name, Value::Object(item))
            })
            .collect();
        (map, truncated, with_pct)
    };
    let (by_provider_full, truncated_providers, _) =
        breakdown(&|e: &Event| provider_of(&e.upstream).to_string());
    // Go provider stats carry no avgSavingsPct.
    let by_provider: Map<String, Value> = by_provider_full
        .into_iter()
        .map(|(name, mut item)| {
            if let Value::Object(map) = &mut item {
                map.remove("avgSavingsPct");
            }
            (name, item)
        })
        .collect();
    let (by_model, truncated_models, _) = breakdown(&|e: &Event| e.model.clone());

    let mut by_category: BTreeMap<String, crate::rtk::CategoryCount> = BTreeMap::new();
    for e in &savers {
        for (filter, count) in &e.rtk_category_counts {
            let entry = by_category.entry(filter.clone()).or_default();
            entry.count += count.count;
            entry.tokens_saved += count.tokens_saved;
            entry.compressed_outputs += count.compressed_outputs;
        }
    }

    // Hourly UTC trend; unbounded window returns none (Go).
    let trend: Vec<Value> = if window.cutoff_ms.is_none() {
        Vec::new()
    } else {
        let mut hours: BTreeMap<i64, (i64, i64)> = BTreeMap::new();
        for e in &savers {
            let hour = e.timestamp.div_euclid(HOUR_MS) * HOUR_MS;
            let entry = hours.entry(hour).or_default();
            entry.0 += 1;
            entry.1 += e.tokens_saved;
        }
        hours
            .into_iter()
            .map(|(hour, (count, saved))| {
                json!({
                    "hour": rfc3339_s(hour),
                    "count": count,
                    "tokensSaved": saved,
                })
            })
            .collect()
    };

    let mut top: Vec<&Event> = savers.clone();
    top.sort_by(|a, b| {
        b.tokens_saved
            .cmp(&a.tokens_saved)
            .then(b.timestamp.cmp(&a.timestamp))
            .then(b.id.cmp(&a.id))
    });
    top.truncate(10);
    let top_savers: Vec<Value> = top
        .into_iter()
        .map(|e| {
            json!({
                "requestId": e.id.to_string(),
                "timestamp": rfc3339_s(e.timestamp),
                "provider": provider_of(&e.upstream),
                "model": e.model,
                "mode": "rtk",
                "originalTokens": e.rtk_original_tokens,
                "compressedTokens": (e.rtk_original_tokens - e.tokens_saved).max(0),
                "tokensSaved": e.tokens_saved,
                "savingsPct": num(pct(e)),
                "durationMs": e.duration_ms,
                "estimatedUsd": 0,
            })
        })
        .collect();

    let mut out = json!({
        "totalRequests": savers.len(),
        "totalTokensSaved": total_saved,
        "avgSavingsPct": num(avg_pct),
        "avgDurationMs": avg_duration,
        "byMode": {
            "rtk": {
                "count": savers.len(),
                "tokensSaved": total_saved,
                "avgSavingsPct": num(avg_pct),
            }
        },
        "byProvider": by_provider,
        "byModel": by_model,
        "trend": trend,
        "totalSkipped": 0,
        "period": window.label(raw),
        "truncatedProviders": truncated_providers,
        "truncatedModels": truncated_models,
        "validationFallbacks": 0,
        "realUsage": {
            "requestsWithReceipts": 0,
            "promptTokens": 0,
            "completionTokens": 0,
            "totalTokens": 0,
            "cacheReadTokens": 0,
            "cacheWriteTokens": 0,
            "estimatedUsdSaved": 0,
            "bySource": {},
        },
        "roiTokensPerMs": 0,
        "topSavers": top_savers,
    });
    if !by_category.is_empty() {
        out["byRtkCategory"] = serde_json::to_value(by_category).unwrap_or_else(|_| json!({}));
    }
    out
}

/// The period resolvers' combined answer, exposed for the
/// recording evidence in
/// `porting/README.md` (the views
/// above are the public surface).
#[doc(hidden)]
pub fn period_resolution(period: &str, views: Option<&str>, now_ms: i64, tz: &Tz) -> Value {
    let (daily, days, since_ms) = match resolve_stats_window(period, now_ms, tz) {
        StatsWindow::Since(since_ms) => (false, 0, json!(since_ms)),
        StatsWindow::Daily(days) => (true, days, Value::Null),
    };
    let (chart_kind, chart_count) = match parse_chart_period(period) {
        ChartKind::Today => ("today", 24),
        ChartKind::Hourly(count) if period == "24h" => ("24h", count),
        ChartKind::Hourly(count) => ("hourly", count),
        ChartKind::Month => ("month", 0),
        ChartKind::Daily(count) => ("daily", count),
        ChartKind::All => ("all", 0),
    };
    let views = parse_views(views);
    let analytics = resolve_analytics_window(period, now_ms, tz);
    json!({
        "daily": daily,
        "days": days,
        "sinceMs": since_ms,
        "chartKind": chart_kind,
        "chartCount": chart_count,
        "detailsSince": details_since(period, now_ms, tz)
            .map_or_else(String::new, rfc3339_s),
        "views": {
            "provider": true,
            "model": views.model,
            "account": views.account,
            "apiKey": views.api_key,
            "endpoint": views.endpoint,
        },
        "analytics": {
            "cutoffMs": analytics.cutoff_ms.map_or(Value::Null, |ms| json!(ms)),
            "hours": analytics.hours,
            "unbounded": analytics.cutoff_ms.is_none(),
            "label": analytics.label(period),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-22T10:00:00Z.
    fn now() -> i64 {
        days_from_civil(2026, 12, 22) * DAY_MS + 10 * HOUR_MS
    }

    fn event(id: i64, ts: i64, upstream: &str, model: &str, status: &str) -> Event {
        Event {
            id,
            timestamp: ts,
            kind: "chat".to_string(),
            model: model.to_string(),
            requested_model: model.to_string(),
            upstream: upstream.to_string(),
            input_tokens: 100,
            output_tokens: 50,
            cached_tokens: Some(10),
            duration_ms: 1000,
            status: status.to_string(),
            ..Event::default()
        }
    }

    /// Multi-day, multi-model, ok+error seed: today (UTC) two
    /// zen ok + one kilo ok + one zen error, yesterday one zen
    /// ok, three days ago one kilo error.
    fn seeded() -> Vec<Event> {
        let n = now();
        vec![
            event(1, n - 3 * DAY_MS, "kilo", "kilo-auto/free", "error"),
            event(2, n - DAY_MS, "zen", "big-pickle", "ok"),
            event(3, n - 2 * HOUR_MS, "zen", "big-pickle", "ok"),
            event(4, n - HOUR_MS, "zen", "gpt-5-codex", "ok"),
            event(5, n - 30 * 60_000, "kilo", "kilo-auto/free", "ok"),
            event(6, n - 10 * 60_000, "zen", "big-pickle", "error"),
        ]
    }

    #[test]
    fn stats_raw_window_totals_and_breakdowns() {
        let tz = Tz::fixed(0);
        let view = usage_stats_view(&seeded(), &[], "today", None, now(), &tz);
        // 3 ok + 1 error today, counted once each.
        assert_eq!(view["totalRequests"], json!(4));
        assert_eq!(view["totalErrors"], json!(1));
        assert_eq!(view["successRate"], json!(75));
        assert_eq!(view["totalPromptTokens"], json!(300));
        assert_eq!(view["totalCompletionTokens"], json!(150));
        assert_eq!(view["totalCachedTokens"], json!(30));
        assert_eq!(view["totalCost"], json!(0));
        let zen = &view["byProvider"]["opencode"];
        assert_eq!(zen["requests"], json!(2));
        assert_eq!(zen["errors"], json!(0));
        assert_eq!(zen["lastUsed"], json!("2026-12-22T09:00:00Z"));
        assert_eq!(view["byProvider"]["kilocode"]["requests"], json!(1));
        let model = &view["byModel"]["big-pickle (opencode)"];
        assert_eq!(model["rawModel"], json!("big-pickle"));
        assert_eq!(model["provider"], json!("opencode"));
        assert_eq!(model["avgTps"], json!(50));
        assert_eq!(model["avgSpeed"], json!(50));
        let account = &view["byAccount"]["big-pickle (opencode - OpenCode Free)"];
        assert_eq!(account["connectionId"], json!("opencode"));
        assert_eq!(account["accountName"], json!("OpenCode Free"));
        let key = &view["byApiKey"]["local-no-key|big-pickle|opencode"];
        assert_eq!(key["keyName"], json!("Local (No Key)"));
        assert_eq!(key["apiKeyMasked"], json!("local-no-key"));
        let endpoint = &view["byEndpoint"]["/v1/chat/completions|big-pickle|opencode"];
        assert_eq!(endpoint["endpoint"], json!("/v1/chat/completions"));
        // Recent: newest success first, error row excluded.
        let recent = view["recentRequests"].as_array().unwrap();
        assert_eq!(recent[0]["model"], json!("kilo-auto/free"));
        assert_eq!(recent[0]["status"], json!("ok"));
        assert_eq!(view["activeRequests"], json!([]));
        assert_eq!(view["pending"], json!({"byModel": {}, "byAccount": {}}));
        // The error 10 minutes ago is outside the 10s window.
        assert_eq!(view["errorProvider"], json!(""));
    }

    #[test]
    fn stats_daily_window_double_counts_errors_like_go() {
        let tz = Tz::fixed(0);
        // 7d daily: three day-rows exist, all included. Daily
        // requests include errors (4 ok + 2 error = 6) and the
        // handler adds totalErrors again: 6 + 2 = 8.
        let view = usage_stats_view(&seeded(), &[], "7d", None, now(), &tz);
        assert_eq!(view["totalRequests"], json!(8));
        assert_eq!(view["totalErrors"], json!(2));
        assert_eq!(view["successRate"], json!(75));
        assert_eq!(view["totalPromptTokens"], json!(400));
        let zen = &view["byProvider"]["opencode"];
        assert_eq!(zen["requests"], json!(4));
        assert_eq!(zen["errors"], json!(1));
        assert!(zen.get("lastUsed").is_none());
        assert_eq!(
            view["byModel"]["big-pickle (opencode)"]["lastUsed"],
            json!("")
        );
        // Daily byAccount is per connection: first model wins.
        let account = &view["byAccount"]["big-pickle (opencode - OpenCode Free)"];
        assert_eq!(account["requests"], json!(3));
        // Error-only day still creates provider/model buckets.
        assert_eq!(view["byProvider"]["kilocode"]["requests"], json!(2));
        assert_eq!(view["byProvider"]["kilocode"]["errors"], json!(1));
    }

    #[test]
    fn stats_views_none_and_subset() {
        let tz = Tz::fixed(0);
        let none = usage_stats_view(&seeded(), &[], "today", Some("none"), now(), &tz);
        assert_eq!(none["byModel"], json!({}));
        assert_eq!(none["byAccount"], json!({}));
        assert!(!none["byProvider"].as_object().unwrap().is_empty());
        let subset = usage_stats_view(&seeded(), &[], "today", Some("model, bogus"), now(), &tz);
        assert!(!subset["byModel"].as_object().unwrap().is_empty());
        assert_eq!(subset["byEndpoint"], json!({}));
    }

    #[test]
    fn stats_period_fallbacks() {
        let tz = Tz::fixed(7 * 3600);
        // Unknown period is the 7d daily window; empty is today
        // (local midnight, so the 03:00Z event is today in WIB).
        let unknown = usage_stats_view(&seeded(), &[], "last-tuesday", None, now(), &tz);
        assert_eq!(unknown["totalErrors"], json!(2));
        let empty = usage_stats_view(&seeded(), &[], "", None, now(), &tz);
        assert_eq!(empty["totalRequests"], json!(4));
        let month = usage_stats_view(&seeded(), &[], "month", None, now(), &tz);
        assert_eq!(month["totalRequests"], json!(6));
        assert_eq!(month["totalErrors"], json!(2));
    }

    #[test]
    fn chart_buckets_sum_to_stats() {
        let tz = Tz::fixed(0);
        let events = seeded();
        let chart = usage_chart_view(&events, "7d", now(), &tz);
        let buckets = chart.as_array().unwrap();
        assert_eq!(buckets.len(), 7);
        assert_eq!(buckets[6]["label"], json!("Dec 22"));
        let chart_tokens: i64 = buckets.iter().map(|b| b["tokens"].as_i64().unwrap()).sum();
        let stats = usage_stats_view(&events, &[], "7d", None, now(), &tz);
        let stats_tokens = stats["totalPromptTokens"].as_i64().unwrap()
            + stats["totalCompletionTokens"].as_i64().unwrap();
        assert_eq!(chart_tokens, stats_tokens);
        // Family split sums to the bucket total.
        for bucket in buckets {
            let split: i64 = bucket["byModel"]
                .as_object()
                .unwrap()
                .values()
                .map(|v| v.as_i64().unwrap())
                .sum();
            assert_eq!(split, bucket["tokens"].as_i64().unwrap());
        }
        let today = usage_chart_view(&events, "today", now(), &tz);
        let hours = today.as_array().unwrap();
        assert_eq!(hours.len(), 24);
        assert_eq!(hours[0]["label"], json!("00:00"));
        assert_eq!(hours[8]["tokens"], json!(150));
        assert_eq!(hours[9]["tokens"], json!(300));
        let all = usage_chart_view(&events, "all", now(), &tz);
        assert_eq!(all.as_array().unwrap().len(), 4);
        assert_eq!(usage_chart_view(&[], "all", now(), &tz), json!([]));
        assert_eq!(
            usage_chart_view(&[], "24h", now(), &tz)
                .as_array()
                .unwrap()
                .len(),
            24
        );
    }

    #[test]
    fn model_families() {
        assert_eq!(model_family_name("gpt-5.6-sol"), "gpt");
        assert_eq!(model_family_name("oc/big-pickle"), "big");
        assert_eq!(model_family_name("qwen3.8-max"), "qwen");
        assert_eq!(model_family_name("qfmodel"), "qwen");
        assert_eq!(model_family_name("85d2a64e-1234"), "other");
        assert_eq!(model_family_name(""), "unknown");
        assert_eq!(model_family_name("stepaudio-2"), "step");
        assert_eq!(model_family_name("-free"), "other");
    }

    #[test]
    fn dashboard_lifetime_and_nodes() {
        let tz = Tz::fixed(0);
        let view = usage_dashboard_view(&seeded(), now(), &tz);
        let lifetime = &view["lifetime"];
        assert_eq!(lifetime["totalRequests"], json!(6));
        assert_eq!(lifetime["totalTokens"], json!(600));
        assert_eq!(lifetime["peakTokens"], json!(450));
        assert_eq!(lifetime["peakDate"], json!("2026-12-22"));
        assert_eq!(lifetime["currentStreak"], json!(2));
        assert_eq!(lifetime["longestStreak"], json!(2));
        assert_eq!(lifetime["successRate"], json!(66.7));
        assert_eq!(lifetime["topModel"]["model"], json!("big-pickle"));
        assert_eq!(lifetime["topModel"]["tokens"], json!(300));
        // cached 10 of prompt 100 on every success row.
        assert_eq!(lifetime["cacheHitRate"], json!(10));
        let daily = view["daily"].as_array().unwrap();
        assert_eq!(daily.len(), 3);
        assert_eq!(daily[2]["date"], json!("2026-12-22"));
        assert_eq!(daily[2]["requests"], json!(4));
        // Under the 50/10 request floors: no node rows.
        assert_eq!(view["nodes"], json!([]));
        assert_eq!(view["models"], json!([]));
    }

    #[test]
    fn dashboard_node_scoring() {
        let tz = Tz::fixed(0);
        let events: Vec<Event> = (0..60)
            .map(|i| event(i, now() - i * 60_000, "zen", "big-pickle", "ok"))
            .collect();
        let view = usage_dashboard_view(&events, now(), &tz);
        let nodes = view["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["name"], json!("opencode"));
        assert_eq!(nodes[0]["requests"], json!(60));
        assert_eq!(nodes[0]["successRate"], json!(100));
        assert_eq!(nodes[0]["avgLatencyMs"], json!(1000));
        assert_eq!(nodes[0]["avgTtftMs"], Value::Null);
        assert_eq!(nodes[0]["avgSpeed"], json!(50));
        assert_eq!(nodes[0]["hasPerfData"], json!(true));
        // 100*0.6 + 100*0.2 + 80*0.2 = 96.
        assert_eq!(nodes[0]["score"], json!(96));
        let models = view["models"].as_array().unwrap();
        assert_eq!(models[0]["model"], json!("big-pickle"));
    }

    #[test]
    fn details_paging_and_id_roundtrip() {
        let tz = Tz::fixed(0);
        let events = seeded();
        let page = request_details_view(&events, Some("2"), Some("1"), "", now(), &tz);
        assert_eq!(page["total"], json!(6));
        assert_eq!(page["limit"], json!(2));
        assert_eq!(page["offset"], json!(1));
        let rows = page["details"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        // Newest first: the error row, then the kilo success.
        assert_eq!(rows[0]["status"], json!("success"));
        assert_eq!(rows[0]["provider"], json!("kilocode"));
        assert_eq!(rows[0]["connectionId"], json!("kilocode"));
        assert_eq!(rows[0]["account"], json!("Kilo Code"));
        assert_eq!(rows[0]["protocol"], json!("OpenAI-Chat"));
        assert_eq!(rows[0]["cost"], json!(0));
        let id = rows[0]["id"].as_str().unwrap().to_string();
        let (status, detail) = request_detail_view(&events, &id);
        assert_eq!(status, 200);
        assert_eq!(detail["detail"]["id"], json!(id));
        assert_eq!(detail["detail"]["status"], json!("success"));
        assert_eq!(detail["detail"]["request"], json!({"messages": []}));
        assert_eq!(detail["detail"]["response"], json!({"content": ""}));
        assert_eq!(
            detail["detail"]["cacheSource"],
            json!("Upstream (Provider)")
        );
        // Period window and limit clamping.
        let today = request_details_view(&events, Some("500"), None, "today", now(), &tz);
        assert_eq!(today["total"], json!(4));
        assert_eq!(today["limit"], json!(50));
        let (status, body) = request_detail_view(&events, "123-nope");
        assert_eq!(status, 404);
        assert_eq!(body["error"]["message"], json!("request detail not found"));
        assert_eq!(body["error"]["code"], json!("model_not_found"));
    }

    #[test]
    fn detail_error_shape() {
        let mut failed = event(9, now(), "zen", "big-pickle", "error");
        failed.status_code = Some(429);
        let (status, body) = request_detail_view(&[failed], &format!("{}-big-pickle", now()));
        assert_eq!(status, 200);
        assert_eq!(body["detail"]["status"], json!("error"));
        assert_eq!(body["detail"]["response"]["status"], json!(429));
        assert_eq!(body["detail"]["response"]["error"], json!("request failed"));
    }

    #[test]
    fn empty_store_shapes() {
        let tz = Tz::fixed(0);
        let stats = usage_stats_view(&[], &[], "today", None, now(), &tz);
        assert_eq!(stats["totalRequests"], json!(0));
        assert_eq!(stats["successRate"], Value::Null);
        assert_eq!(stats["byProvider"], json!({}));
        assert_eq!(stats["recentRequests"], json!([]));
        let dashboard = usage_dashboard_view(&[], now(), &tz);
        assert_eq!(dashboard["daily"], json!([]));
        assert_eq!(dashboard["lifetime"]["topModel"], Value::Null);
        assert_eq!(dashboard["lifetime"]["successRate"], Value::Null);
        assert_eq!(dashboard["lifetime"]["peakDate"], json!(""));
        let details = request_details_view(&[], None, None, "", now(), &tz);
        assert_eq!(
            details,
            json!({"details": [], "total": 0, "limit": 50, "offset": 0})
        );
        let stream = usage_stream_payload(&[], &[], now());
        assert_eq!(stream["activeRequests"], json!([]));
        assert_eq!(stream["recentRequests"], json!([]));
        assert_eq!(stream["errorProvider"], json!(""));
    }

    #[test]
    fn stream_payload_active_recent_pending() {
        let flight = InFlight {
            id: 1,
            timestamp: now(),
            client: "curl".to_string(),
            model: "big-pickle".to_string(),
            requested_model: "combo/fast".to_string(),
            upstream: "zen".to_string(),
        };
        let mut recent_error = event(7, now() - 1000, "kilo", "kilo-auto/free", "error");
        recent_error.input_tokens = 10;
        recent_error.output_tokens = 0;
        let payload = usage_stream_payload(&[recent_error], &[flight], now());
        let active = payload["activeRequests"].as_array().unwrap();
        assert_eq!(active[0]["account"], json!("OpenCode Free"));
        assert_eq!(active[0]["requestedModel"], json!("combo/fast"));
        assert_eq!(active[0]["count"], json!(1));
        assert_eq!(
            payload["pending"]["byAccount"]["opencode"]["big-pickle (opencode)"],
            json!(1)
        );
        assert_eq!(payload["errorProvider"], json!("kilocode"));
        let recent = payload["recentRequests"].as_array().unwrap();
        assert_eq!(recent[0]["status"], json!("error"));
        assert_eq!(recent[0]["latencyMs"], json!(1000));
        assert!(
            recent[0]["requestId"]
                .as_str()
                .unwrap()
                .ends_with("-kilo-auto/free")
        );
    }

    #[test]
    fn connection_usage_and_empty_analytics() {
        let tz = Tz::fixed(0);
        assert_eq!(
            connection_usage_view("opencode"),
            (200, json!({"plan": "opencode", "quotas": {}}))
        );
        assert_eq!(
            connection_usage_view("kilocode"),
            (200, json!({"plan": "kilocode", "quotas": {}}))
        );
        assert_eq!(connection_usage_view("").0, 400);
        assert_eq!(connection_usage_view("codex-1").0, 404);

        let keys = usage_api_keys_view(&[], &[], "7d", now(), &tz);
        assert_eq!(keys["period"], json!("7d"));
        assert_eq!(keys["keys"], json!([]));
        assert_eq!(
            usage_api_keys_view(&[], &[], "all", now(), &tz)["period"],
            json!("all")
        );
        assert_eq!(
            usage_api_keys_view(&[], &[], "", now(), &tz)["period"],
            json!("")
        );

        let cache = cache_stats_view(Some("30d"), None, None, now(), &tz);
        assert_eq!(cache["promptCache"]["period"], json!("30d"));
        assert_eq!(cache["semanticCache"]["hitRate"], json!("0.0"));
        assert_eq!(cache["trend"], json!([]));
        assert_eq!(cache["config"]["semanticCacheEnabled"], json!(false));
        let cache_default = cache_stats_view(None, None, Some("9999"), now(), &tz);
        assert_eq!(cache_default["promptCache"]["period"], json!("720h"));

        let entries = cache_entries_view(Some("0"), Some("-1"));
        assert_eq!(entries["entries"], json!([]));
        assert_eq!(entries["pagination"]["page"], json!(1));
        assert_eq!(entries["pagination"]["limit"], json!(20));
        assert_eq!(entries["pagination"]["totalPages"], json!(1));

        let compression = compression_analytics_view(&[], Some("24h"), None, now(), &tz);
        assert_eq!(compression["period"], json!("24h"));
        assert_eq!(compression["byMode"], json!({}));
        assert_eq!(compression["trend"], json!([]));
        assert_eq!(compression["realUsage"]["bySource"], json!({}));
        assert!(compression.get("bySkipReason").is_none());
        let legacy = compression_analytics_view(&[], None, Some("all"), now(), &tz);
        assert_eq!(legacy["period"], json!("all"));
    }
    #[test]
    fn compression_analytics_aggregates_rtk_events() {
        let tz = Tz::fixed(0);
        let mut a = event(1, now() - HOUR_MS, "zen", "big-pickle", "ok");
        a.tokens_saved = 200;
        a.rtk_original_tokens = 1000;
        a.duration_ms = 100;
        a.rtk_category_counts.insert(
            "git-status".to_string(),
            crate::rtk::CategoryCount {
                count: 2,
                tokens_saved: 180,
                compressed_outputs: 2,
            },
        );
        let mut b = event(2, now(), "kilo", "kilo-auto/free", "error");
        b.tokens_saved = 50;
        b.rtk_original_tokens = 500;
        b.duration_ms = 300;
        b.rtk_category_counts.insert(
            "git-status".to_string(),
            crate::rtk::CategoryCount {
                count: 1,
                tokens_saved: 40,
                compressed_outputs: 1,
            },
        );
        let plain = event(3, now(), "zen", "big-pickle", "ok");
        let events = vec![a, b, plain];
        let view = compression_analytics_view(&events, Some("24h"), None, now(), &tz);
        assert_eq!(view["totalRequests"], json!(2));
        assert_eq!(view["totalTokensSaved"], json!(250));
        // Go avg: round(mean(20, 10)) = 15; duration mean 200.
        assert_eq!(view["avgSavingsPct"], json!(15));
        assert_eq!(view["avgDurationMs"], json!(200));
        assert_eq!(view["byMode"]["rtk"]["count"], json!(2));
        assert_eq!(view["byProvider"]["opencode"]["tokensSaved"], json!(200));
        assert!(
            view["byProvider"]["opencode"]
                .get("avgSavingsPct")
                .is_none()
        );
        assert_eq!(view["byModel"]["big-pickle"]["avgSavingsPct"], json!(20));
        assert_eq!(view["byRtkCategory"]["git-status"]["count"], json!(3));
        assert_eq!(
            view["byRtkCategory"]["git-status"]["tokensSaved"],
            json!(220)
        );
        assert_eq!(
            view["byRtkCategory"]["git-status"]["compressedOutputs"],
            json!(3)
        );
        assert_eq!(view["trend"].as_array().unwrap().len(), 2);
        assert_eq!(view["topSavers"][0]["tokensSaved"], json!(200));
        assert_eq!(view["topSavers"][0]["compressedTokens"], json!(800));
        assert_eq!(view["topSavers"][0]["mode"], json!("rtk"));
        // Unbounded: no trend (Go), totals kept.
        let all = compression_analytics_view(&events, Some("all"), None, now(), &tz);
        assert_eq!(all["trend"], json!([]));
        assert_eq!(all["totalTokensSaved"], json!(250));
        // Usage stats carries the total only when nonzero.
        let stats = usage_stats_view(&events, &[], "24h", None, now(), &tz);
        assert_eq!(stats["totalTokensSaved"], json!(250));
        let none = usage_stats_view(&events[2..], &[], "24h", None, now(), &tz);
        assert!(none.get("totalTokensSaved").is_none());
    }

    #[test]
    fn usage_by_key_buckets_live_deleted_and_local() {
        let tz = Tz::fixed(0);
        let mut keyed = event(1, now(), "zen", "big-pickle", "ok");
        keyed.api_key_id = "key-1".to_string();
        keyed.api_key_name = "Buyer A".to_string();
        keyed.api_key_display = "sk-a•••1234".to_string();
        keyed.cost = 0.5;
        let mut deleted = event(2, now(), "zen", "big-pickle", "ok");
        deleted.api_key_id = "key-gone".to_string();
        deleted.api_key_name = "Buyer Gone".to_string();
        deleted.api_key_display = "sk-g•••9999".to_string();
        let local = event(3, now(), "zen", "big-pickle", "ok");
        let mut failed = event(4, now(), "zen", "big-pickle", "error");
        failed.api_key_id = "key-1".to_string();
        let events = vec![keyed, deleted, local, failed];
        let live = vec![(
            "key-1".to_string(),
            "Buyer A".to_string(),
            "sk-a•••1234".to_string(),
            true,
        )];
        let view = usage_api_keys_view(&events, &live, "all", now(), &tz);
        let keys = view["keys"].as_array().expect("keys");
        assert_eq!(keys.len(), 3, "{view}");
        let by_id = |id: &str| keys.iter().find(|k| k["id"] == id).expect("bucket");
        assert_eq!(by_id("key-1")["requests"], json!(2));
        assert_eq!(by_id("key-1")["errors"], json!(1));
        assert_eq!(by_id("key-1")["active"], json!(true));
        assert_eq!(by_id("key-1")["name"], json!("Buyer A"));
        // Deleted key: history retained, snapshot label, inactive.
        assert_eq!(by_id("key-gone")["name"], json!("Buyer Gone"));
        assert_eq!(by_id("key-gone")["active"], json!(false));
        assert_eq!(by_id("key-gone")["keyDisplay"], json!("sk-g•••9999"));
        assert_eq!(by_id("")["name"], json!("No client key"));
        assert_eq!(view["totals"]["requests"], json!(4));
        // Stats byApiKey: keyed bucket keyed by id, local intact.
        let stats = usage_stats_view(&events, &[], "24h", None, now(), &tz);
        let by_key = &stats["byApiKey"];
        assert_eq!(
            by_key["key-1|big-pickle|opencode"]["keyName"],
            json!("Buyer A"),
            "{by_key}"
        );
        assert_eq!(
            by_key["local-no-key|big-pickle|opencode"]["apiKeyMasked"],
            json!("local-no-key")
        );
    }
}
