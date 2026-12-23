//! Combo failover + same-model retry decision cores. Combo
//! semantics are 9router-go (F1: lane-prefixed member resolution,
//! strategy honouring); provider-lane retry/rotation/cooldown
//! semantics are bansos Zen/Kilo logic. Originally ported from
//! bansos-router-go `internal/server/chat.go` (findCombo,
//! pickFailover, selectFailover, capability sniffing, the inline
//! same-model retry decision, transient classification, 200-error
//! envelope + stream-error peek) and `internal/catalog` cooldowns.
//! Recorded/diffed/gated in `porting/README.md`; the
//! async attempt driver lives in the server forward path.

use std::collections::{BTreeMap, BTreeSet};

use router_core::config_store::{Combo, SecurityConfig};
use router_providers::zen_catalog::ModelDef;
use router_providers::zen_executor::retry_after_ms;
use router_translator::value::Value;

/// Failover attempts beyond the first for non-combo requests
/// (`maxFailoverRetries`).
pub const MAX_FAILOVER_RETRIES: i64 = 2;
const FAILOVER_CONTEXT_TOLERANCE: f64 = 0.9;
const DEFAULT_COOLDOWN_MS: i64 = 60_000;
const MAX_COOLDOWN_MS: i64 = 15 * 60_000;
const REFUSED_COOLDOWN_MS: i64 = 30 * 60_000;

/// `findCombo`: `combo/<name>` always resolves by name; a bare name
/// resolves only when it is not a real model id. Case-insensitive.
#[must_use]
pub fn find_combo<'a>(
    combos: &'a [Combo],
    requested: &str,
    is_real: impl Fn(&str) -> bool,
) -> Option<&'a Combo> {
    if let Some(name) = requested.strip_prefix("combo/") {
        return combos.iter().find(|c| c.name.eq_ignore_ascii_case(name));
    }
    if is_real(requested) {
        return None;
    }
    combos
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(requested))
}

/// Catalog `Resolve`: exact id, else tolerant `/<id>` suffix match
/// in catalog order.
#[must_use]
pub fn resolve_model<'a>(catalog: &'a [ModelDef], id: &str) -> Option<&'a ModelDef> {
    if let Some(model) = catalog.iter().find(|m| m.id == id) {
        return Some(model);
    }
    let suffix = format!("/{id}");
    catalog.iter().find(|m| m.id.ends_with(&suffix))
}

/// Lane-scoped entry resolution (F1): Go-canonical prefixed
/// entries (`oc/big-pickle`, `kc/kilo-auto/free`) resolve the
/// remainder only within that lane; bare ids keep the tolerant
/// catalog resolve. Mismatched prefixes (`kc/big-pickle`) do
/// not resolve — no cross-lane misroute.
#[must_use]
pub fn resolve_entry<'a>(catalog: &'a [ModelDef], entry: &str) -> Option<&'a ModelDef> {
    let entry = entry.trim();
    if let Some((prefix, rest)) = entry.split_once('/') {
        let source = match prefix {
            "oc" | "opencode" | "zen" => Some("zen"),
            "kc" | "kilocode" | "kilo" => Some("kilo"),
            _ => None,
        };
        if let Some(source) = source {
            if rest.is_empty() {
                return None;
            }
            let lane: Vec<&ModelDef> = catalog.iter().filter(|m| m.source == source).collect();
            if let Some(model) = lane.iter().find(|m| m.id == rest) {
                return Some(model);
            }
            let suffix = format!("/{rest}");
            return lane.into_iter().find(|m| m.id.ends_with(&suffix));
        }
    }
    resolve_model(catalog, entry)
}

/// Canonical identity key: Go modelbreaker shape
/// `provider/model` (`opencode/…`, `kilocode/…`), so same bare
/// id in both lanes never collapses in tried/cooling sets.
#[must_use]
pub fn model_key(model: &ModelDef) -> String {
    let provider = match model.source.as_str() {
        "zen" => "opencode",
        "kilo" => "kilocode",
        other => other,
    };
    format!("{provider}/{}", model.id)
}

/// Build the ordered combo queue: members resolved lane-scoped
/// against the catalog, nested combos flattened (depth/cycle
/// guarded like Go), deduped by canonical identity key,
/// unresolvable members skipped.
///
/// # Errors
/// 400 message when the combo has no available models.
pub fn combo_queue(
    combo: &Combo,
    catalog: &[ModelDef],
    combos: &[Combo],
) -> Result<Vec<ModelDef>, String> {
    fn expand(
        combo: &Combo,
        catalog: &[ModelDef],
        combos: &[Combo],
        depth: usize,
        visiting: &mut BTreeSet<String>,
        seen: &mut BTreeSet<String>,
        queue: &mut Vec<ModelDef>,
    ) {
        if depth > 8 || !visiting.insert(combo.name.to_lowercase()) {
            return;
        }
        for id in &combo.models {
            if let Some(nested) = find_combo(combos, id.trim(), |entry| {
                resolve_entry(catalog, entry).is_some()
            }) {
                expand(nested, catalog, combos, depth + 1, visiting, seen, queue);
            } else if let Some(model) = resolve_entry(catalog, id)
                && seen.insert(model_key(model))
            {
                queue.push(model.clone());
            }
        }
        visiting.remove(&combo.name.to_lowercase());
    }
    let mut seen = BTreeSet::new();
    let mut queue = Vec::new();
    expand(
        combo,
        catalog,
        combos,
        0,
        &mut BTreeSet::new(),
        &mut seen,
        &mut queue,
    );
    if queue.is_empty() {
        return Err(format!(
            "combo {:?} has no available models (tried: {})",
            combo.name,
            combo.models.join(", ")
        ));
    }
    Ok(queue)
}

/// Whether execution honours a stored strategy today:
/// `fallback` (stored order), round-robin spellings and
/// `sticky` (honoured since the F1.1 follow-up; the F1 gap
/// was ordering only — sticky limit already persisted via
/// dashboard writes). Every other UI-offered strategy
/// (capacity/smart/fusion/tokenmaxxing/expiry-first/cascade/
/// lkgp/least-used/usage-based/random/strict-random) is
/// accepted and stored by dashboard writes but executes as
/// stored order; the driver logs a warning per request so
/// the gap is never a silent lie.
#[must_use]
pub fn strategy_honoured(strategy: &str) -> bool {
    matches!(
        strategy,
        "" | "fallback"
            | "round-robin"
            | "roundrobin"
            | "round_robin"
            | "sticky"
            | "fusion"
            | "smart"
    )
}

/// Strategy honouring (F1): `fallback` keeps stored order;
/// round-robin spellings rotate the start member by
/// `rotation` (driver increments per request, failover then
/// walks the rotated order); `sticky` rotates every
/// `sticky_limit` requests. Unhonoured strategies (see
/// `strategy_honoured`) keep stored order.
#[must_use]
pub fn order_queue(
    queue: Vec<ModelDef>,
    strategy: &str,
    rotation: usize,
    sticky_limit: usize,
) -> Vec<ModelDef> {
    if queue.len() < 2
        || !matches!(
            strategy,
            "round-robin" | "roundrobin" | "round_robin" | "sticky"
        )
    {
        return queue;
    }
    let limit = if strategy == "sticky" {
        sticky_limit.max(1)
    } else {
        1
    };
    let start = (rotation / limit) % queue.len();
    let mut ordered = queue[start..].to_vec();
    ordered.extend_from_slice(&queue[..start]);
    ordered
}

/// Attempt budget: `max(maxFailoverRetries, len(comboQueue)-1)`,
/// attempts run `0..=max_attempts`.
#[must_use]
pub fn max_attempts(queue_len: usize) -> i64 {
    let queue_attempts = i64::try_from(queue_len).unwrap_or(i64::MAX) - 1;
    MAX_FAILOVER_RETRIES.max(queue_attempts)
}

/// Security `UpstreamAllowed`: strict mode needs an explicit
/// allowlist entry.
#[must_use]
pub fn upstream_allowed(security: &SecurityConfig, upstream_id: &str) -> bool {
    !security.strict()
        || security
            .allowed_upstreams
            .iter()
            .any(|allowed| allowed == upstream_id)
}

/// Security `CrossProviderFailoverAllowed`.
#[must_use]
pub fn cross_provider_failover_allowed(security: &SecurityConfig) -> bool {
    !security.strict() && security.allow_cross_provider_failover
}

/// `failoverAllowed`: caller opt-out header wins, then policy.
#[must_use]
pub fn failover_allowed(no_failover_header: Option<&str>, security: &SecurityConfig) -> bool {
    no_failover_header != Some("1") && cross_provider_failover_allowed(security)
}

#[allow(clippy::float_cmp)] // Go gap equality parity
/// `pickFailover`: closest-context same-shape model on another
/// source; paid models never fail over (explicit-only).
#[must_use]
pub fn pick_failover(
    origin: &ModelDef,
    catalog: &[ModelDef],
    tried: &BTreeSet<String>,
    allowed: impl Fn(&ModelDef) -> bool,
) -> Option<ModelDef> {
    let mut best: Option<ModelDef> = None;
    let mut best_short = true;
    let mut best_gap = f64::INFINITY;
    for candidate in catalog {
        if (candidate.id == origin.id && candidate.source == origin.source)
            || candidate.paid
            || tried.contains(&model_key(candidate))
            || !allowed(candidate)
        {
            continue;
        }
        if candidate.source == origin.source || candidate.reasoning != origin.reasoning {
            continue;
        }
        if candidate.compat.supports_developer_role != origin.compat.supports_developer_role
            || candidate.compat.supports_reasoning_effort != origin.compat.supports_reasoning_effort
        {
            continue;
        }
        #[allow(clippy::cast_precision_loss)] // Go float64(int) parity
        if (candidate.context_window as f64)
            < (origin.context_window as f64) * FAILOVER_CONTEXT_TOLERANCE
        {
            continue;
        }
        let short = candidate.context_window < origin.context_window;
        #[allow(clippy::cast_precision_loss)] // Go float64(int) parity
        let gap = ((candidate.context_window - origin.context_window) as f64).abs();
        if let Some(current_best) = &best {
            if short != best_short {
                if short {
                    continue;
                }
            } else if gap != best_gap {
                if gap > best_gap {
                    continue;
                }
            } else if candidate.max_tokens <= current_best.max_tokens {
                continue;
            }
        }
        best = Some(candidate.clone());
        best_short = short;
        best_gap = gap;
    }
    best
}

/// `selectFailover`: a combo is the user's ordered list — follow it
/// exactly, paid included, skipping tried/cooling/unusable members.
/// Without a combo, closest-shape pick. `usable` is the security
/// gate over the candidate's source (catalog only carries
/// zen/kilo today; the known-source set mirrors bansos upstreams).
#[must_use]
pub fn select_failover(
    current: &ModelDef,
    catalog: &[ModelDef],
    tried: &BTreeSet<String>,
    security: &SecurityConfig,
    allowed: bool,
    combo_queue: &[ModelDef],
    cooling: &BTreeSet<String>,
) -> Option<ModelDef> {
    if !allowed {
        return None;
    }
    let usable = |candidate: &ModelDef| {
        matches!(
            candidate.source.as_str(),
            "zen" | "kilo" | "llm7" | "ovh" | "local"
        ) && upstream_allowed(security, &candidate.source)
    };
    if !combo_queue.is_empty() {
        for candidate in combo_queue {
            if tried.contains(&model_key(candidate)) || cooling.contains(&model_key(candidate)) {
                continue;
            }
            if usable(candidate) {
                return Some(candidate.clone());
            }
        }
        return None;
    }
    pick_failover(current, catalog, tried, |candidate| {
        !cooling.contains(&model_key(candidate)) && usable(candidate)
    })
}

/// Same-model retry decision (the inline loop in bansos `forward`):
/// retryable on 429/5xx unless `x-should-retry: false`, wait from
/// Retry-After headers else exponential `min(1000<<retry, 8000)`,
/// bounded by the total wait budget. Returns `(retry_ms, wait_ms)`
/// where the actual sleep is `max(retry_ms, 250)`.
#[must_use]
#[allow(clippy::too_many_arguments)] // recorded decision inputs
pub fn retry_decision(
    allowed: bool,
    status: i64,
    x_should_retry: Option<&str>,
    retry_after: &str,
    retry_after_ms_header: &str,
    retry_index: i64,
    waited_ms: i64,
    max_timeout_seconds: i64,
) -> Option<(i64, i64)> {
    let retryable = allowed && (status == 429 || status >= 500) && x_should_retry != Some("false");
    if !retryable {
        return None;
    }
    let retry_ms = retry_after_ms(retry_after, retry_after_ms_header, "").unwrap_or_else(|| {
        // Go: min(int64(1000)<<retry, 8000); retry is bounded by
        // NormalizeRetry (<=10), the shift cannot overflow there.
        let shifted = 1000_i64
            .checked_shl(u32::try_from(retry_index).unwrap_or(63))
            .unwrap_or(i64::MAX);
        shifted.min(8000)
    });
    if waited_ms + retry_ms > max_timeout_seconds * 1000 {
        return None;
    }
    Some((retry_ms, retry_ms.max(250)))
}

/// What parking a transient failure does to the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkAction {
    /// `MarkRateLimited(id, ms)` with this raw ms (clamped inside).
    RateLimited(i64),
    /// `MarkRefused(id)` — 30 minute park.
    Refused,
    /// No cooldown mark (5xx / capability).
    None,
}

/// A transient upstream failure worth failing over from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transient {
    pub wait_ms: i64,
    pub mark: MarkAction,
}

/// Transient classification from the bansos error branch: refused
/// (401/403), `unavailable_model`, capability mismatch messages,
/// 429 and 5xx fail over; anything else is returned to the caller.
/// `cooldown_remaining_ms` is read after the mark in bansos, so the
/// caller passes the post-mark remaining for refused/429 (the
/// driver marks first, then reads — see `mark_then_remaining`).
#[must_use]
pub fn transient_classify(
    status: i64,
    err_code: &str,
    err_msg: &str,
    needs_tools: bool,
    needs_vision: bool,
    retry_after: &str,
    retry_after_ms_header: &str,
) -> Option<Transient> {
    let refused = status == 401 || status == 403;
    let capability = (needs_tools && tools_unsupported(err_msg))
        || (needs_vision && vision_unsupported(err_msg));
    let unavailable = err_code == "unavailable_model";
    let transient_status = refused || unavailable || capability || status == 429 || status >= 500;
    if !transient_status {
        return None;
    }
    // wait_ms for refused/429 is CooldownRemainingMs after marking;
    // -1 signals the driver to mark and read it back.
    let (wait_ms, mark) = if unavailable {
        (5 * 60_000, MarkAction::RateLimited(5 * 60_000))
    } else if refused {
        (-1, MarkAction::Refused)
    } else if status == 429 {
        let ms = retry_after_ms(retry_after, retry_after_ms_header, err_msg).unwrap_or(0);
        (-1, MarkAction::RateLimited(ms))
    } else if status >= 500 {
        (5_000, MarkAction::None)
    } else {
        (0, MarkAction::None)
    };
    Some(Transient { wait_ms, mark })
}

/// `toolsUnsupportedRE` (case-insensitive).
#[must_use]
pub fn tools_unsupported(message: &str) -> bool {
    let lower = message.to_lowercase();
    [
        "does not support tools",
        "does not supports tools",
        "doesn't support tools",
        "doesn't supports tools",
        "not support tools",
        "not supports tools",
        "does not support tool use",
        "does not supports tool use",
        "doesn't support tool use",
        "doesn't supports tool use",
        "not support tool use",
        "not supports tool use",
        "does not support tool calls",
        "does not supports tool calls",
        "doesn't support tool calls",
        "doesn't supports tool calls",
        "not support tool calls",
        "not supports tool calls",
        "does not support function calling",
        "does not supports function calling",
        "doesn't support function calling",
        "doesn't supports function calling",
        "not support function calling",
        "not supports function calling",
        "support tool use",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// `visionUnsupported` (case-insensitive).
#[must_use]
pub fn vision_unsupported(message: &str) -> bool {
    let lower = message.to_lowercase();
    if lower.contains("image input is not supported") {
        return true;
    }
    for verb in [
        "does not support",
        "does not supports",
        "doesn't support",
        "doesn't supports",
        "not support",
        "not supports",
    ] {
        for noun in ["vision", "image", "images", "image input", "multimodal"] {
            if lower.contains(&format!("{verb} {noun}")) {
                return true;
            }
        }
    }
    false
}

/// `declaredToolNames`: function-tool names plus bare tool names.
#[must_use]
pub fn declared_tool_names(body: &Value) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let Some(Value::Array(tools)) = body.get("tools") else {
        return names;
    };
    for tool in tools {
        if let Some(function) = tool.get("function")
            && matches!(function, Value::Object(_))
        {
            if let Some(name) = function.get("name").and_then(Value::as_str) {
                names.insert(name.to_string());
            }
        } else if let Some(name) = tool.get("name").and_then(Value::as_str) {
            names.insert(name.to_string());
        }
    }
    names
}

/// `hasImageInput`: any message content part typed as an image.
#[must_use]
pub fn has_image_input(body: &Value) -> bool {
    let Some(Value::Array(messages)) = body.get("messages") else {
        return false;
    };
    for message in messages {
        let Some(Value::Array(parts)) = message.get("content") else {
            continue;
        };
        for part in parts {
            if matches!(
                part.get("type").and_then(Value::as_str),
                Some("image_url" | "input_image" | "image")
            ) {
                return true;
            }
        }
    }
    false
}

/// `hasImage`: the model accepts image input.
#[must_use]
pub fn has_image(model: &ModelDef) -> bool {
    model.input.iter().any(|input| input == "image")
}

/// Capability pre-check: `(needs_tools, needs_vision, incapable,
/// what)` where `what` is the bansos message noun when incapable.
#[must_use]
pub fn capability(body: &Value, model: &ModelDef) -> (bool, bool, bool, &'static str) {
    let needs_tools = !declared_tool_names(body).is_empty();
    let needs_vision = has_image_input(body);
    let incapable =
        (needs_tools && model.supports_tools == Some(false)) || (needs_vision && !has_image(model));
    let what = if needs_vision && !has_image(model) {
        "image input"
    } else {
        "tool calls"
    };
    (needs_tools, needs_vision, incapable, what)
}

/// Per-model cooldown parks (`internal/catalog`): rate-limited
/// clamps to [1s, 15m] with a 60s default, refused parks 30m,
/// expired entries drop on read.
#[derive(Debug, Default)]
pub struct Cooldowns {
    cool_until: BTreeMap<String, i64>,
}

impl Cooldowns {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mark_rate_limited(&mut self, id: &str, retry_after_ms: i64, now_ms: i64) {
        let mut ms = retry_after_ms;
        if ms <= 0 {
            ms = DEFAULT_COOLDOWN_MS;
        }
        ms = ms.clamp(1_000, MAX_COOLDOWN_MS);
        self.cool_until.insert(id.to_string(), now_ms + ms);
    }

    pub fn mark_refused(&mut self, id: &str, now_ms: i64) {
        self.cool_until
            .insert(id.to_string(), now_ms + REFUSED_COOLDOWN_MS);
    }

    pub fn is_cooling_down(&mut self, id: &str, now_ms: i64) -> bool {
        match self.cool_until.get(id) {
            None => false,
            Some(until) if *until <= now_ms => {
                self.cool_until.remove(id);
                false
            }
            Some(_) => true,
        }
    }

    pub fn remaining_ms(&mut self, id: &str, now_ms: i64) -> i64 {
        match self.cool_until.get(id) {
            None => 0,
            Some(until) => {
                let remaining = until - now_ms;
                if remaining <= 0 {
                    self.cool_until.remove(id);
                    0
                } else {
                    remaining
                }
            }
        }
    }

    /// Snapshot of (model id, cool-until ms) pairs in id
    /// order, for dashboard reads; expired entries are
    /// included, the caller filters against its clock.
    #[must_use]
    pub fn snapshot(&self) -> Vec<(String, i64)> {
        self.cool_until
            .iter()
            .map(|(id, until)| (id.clone(), *until))
            .collect()
    }

    /// Ids currently parked (expired dropped), for failover picks.
    pub fn cooling_ids(&mut self, now_ms: i64) -> BTreeSet<String> {
        self.cool_until.retain(|_, until| *until > now_ms);
        self.cool_until.keys().cloned().collect()
    }

    /// Lift one model's cooldown park (dashboard breaker
    /// reset); absent ids are a no-op like Go's reset.
    pub fn clear(&mut self, id: &str) {
        self.cool_until.remove(id);
    }

    /// Lift every cooldown park (dashboard reset-all).
    pub fn clear_all(&mut self) {
        self.cool_until.clear();
    }

    /// Apply a transient mark and read back the wait bansos reports
    /// (`CooldownRemainingMs` after marking for refused/429).
    pub fn apply_mark(&mut self, id: &str, transient: Transient, now_ms: i64) -> i64 {
        match transient.mark {
            MarkAction::RateLimited(ms) => self.mark_rate_limited(id, ms, now_ms),
            MarkAction::Refused => self.mark_refused(id, now_ms),
            MarkAction::None => {}
        }
        if transient.wait_ms < 0 {
            self.remaining_ms(id, now_ms)
        } else {
            transient.wait_ms
        }
    }
}

/// The 200-with-error-envelope check: JSON body carrying `error`
/// and no `choices` fails over with the envelope message.
#[must_use]
pub fn envelope_error(body: &[u8], content_type: Option<&str>) -> Option<String> {
    if !content_type.is_some_and(|ct| ct.contains("json")) {
        return None;
    }
    let peek = Value::parse(&String::from_utf8_lossy(body)).ok()?;
    let error = peek.get("error")?;
    if matches!(error, Value::Null | Value::Undefined) {
        return None;
    }
    if peek.get("choices").is_some() {
        return None;
    }
    let mut message = "upstream returned an error under HTTP 200".to_string();
    if let Some(text) = error.get("message").and_then(Value::as_str) {
        message = text.to_string();
    }
    Some(message)
}

/// Buffered `peekStreamError`: scan complete SSE frames (64KiB cap)
/// for a first-frame error before any choices/type frame. Returns
/// the error message, or empty when the stream looks usable. The
/// Go original reads ahead with a 5s deadline and replays; here the
/// body is already buffered whole.
#[must_use]
pub fn peek_stream_error(body: &[u8], content_type: Option<&str>) -> String {
    if content_type.is_some_and(|ct| ct.contains("json")) {
        return String::new();
    }
    let taken = &body[..body.len().min(65_536)];
    let text = String::from_utf8_lossy(taken).replace("\r\n", "\n");
    let mut scanned = 0;
    loop {
        let Some(end) = text[scanned..].find("\n\n") else {
            return String::new();
        };
        let frame = &text[scanned..scanned + end];
        scanned += end + 2;
        let Some(data) = frame_data(frame) else {
            continue;
        };
        if data.is_empty() {
            continue;
        }
        if data == "[DONE]" {
            return String::new();
        }
        let Ok(value) = Value::parse(&data) else {
            return String::new();
        };
        let message = router_translator::responses_endpoint::sse_error_message(&value);
        if !message.is_empty() {
            return message;
        }
        if value.get("choices").is_some() || value.get("type").and_then(Value::as_str).is_some() {
            return String::new();
        }
    }
}

/// SSE frame `data:` payload join (bansos `frameData` shape; the
/// translator's recorded helper is reused by the driver where the
/// full frame grammar matters).
fn frame_data(frame: &str) -> Option<String> {
    for line in frame.split('\n') {
        if let Some(rest) = line.strip_prefix("data:") {
            return Some(rest.trim().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, source: &str, context: i64) -> ModelDef {
        ModelDef {
            id: id.to_string(),
            source: source.to_string(),
            context_window: context,
            ..ModelDef::default()
        }
    }

    #[test]
    fn combo_find_and_queue() {
        let combos = vec![Combo {
            name: "Fast".to_string(),
            models: vec!["b".to_string(), "a/x".to_string(), "x".to_string()],
        }];
        assert!(find_combo(&combos, "combo/fast", |_| true).is_some());
        assert!(find_combo(&combos, "fast", |_| true).is_none());
        assert!(find_combo(&combos, "fast", |_| false).is_some());
        let catalog = vec![model("a/x", "zen", 100), model("b", "kilo", 100)];
        let queue = combo_queue(&combos[0], &catalog, &combos).expect("queue");
        assert_eq!(
            queue.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["b", "a/x"]
        );
    }

    #[test]
    fn combo_prefixed_members_execute() {
        // F1 acceptance: oc/kc members resolve lane-scoped.
        let catalog = vec![
            model("big-pickle", "zen", 100),
            model("iceman-free", "zen", 100),
            model("kilo-auto/free", "kilo", 100),
            model("x", "zen", 100),
            model("x", "kilo", 100),
        ];
        let combo = |models: &[&str]| Combo {
            name: "fast".to_string(),
            models: models
                .iter()
                .map(std::string::ToString::to_string)
                .collect(),
        };
        let keys = |q: &[ModelDef]| q.iter().map(model_key).collect::<Vec<_>>();
        let q = combo_queue(
            &combo(&["oc/big-pickle", "kc/kilo-auto/free"]),
            &catalog,
            &[],
        )
        .expect("queue");
        assert_eq!(keys(&q), ["opencode/big-pickle", "kilocode/kilo-auto/free"]);
        // Bare regression + dedupe across spellings.
        let q = combo_queue(
            &combo(&[
                "big-pickle",
                "oc/big-pickle",
                "kilo-auto/free",
                "kc/kilo-auto/free",
            ]),
            &catalog,
            &[],
        )
        .expect("queue");
        assert_eq!(keys(&q), ["opencode/big-pickle", "kilocode/kilo-auto/free"]);
        // Mismatched prefixes dropped, no misroute.
        let q = combo_queue(&combo(&["kc/big-pickle", "oc/iceman-free"]), &catalog, &[])
            .expect("queue");
        assert_eq!(keys(&q), ["opencode/iceman-free"]);
        assert!(combo_queue(&combo(&["kc/big-pickle"]), &catalog, &[]).is_err());
        assert!(resolve_entry(&catalog, "OC/big-pickle").is_none());
        assert!(resolve_entry(&catalog, "oc/").is_none());
        // Same bare id both lanes: two entries, failover crosses.
        let q = combo_queue(&combo(&["oc/x", "kc/x"]), &catalog, &[]).expect("queue");
        assert_eq!(keys(&q), ["opencode/x", "kilocode/x"]);
        let tried = BTreeSet::from(["opencode/x".to_string()]);
        let next = select_failover(
            &q[0],
            &catalog,
            &tried,
            &router_core::config_store::normalize_security(None),
            true,
            &q,
            &BTreeSet::new(),
        )
        .expect("next");
        assert_eq!(model_key(&next), "kilocode/x");
        // Nested combo flatten + cycle guard.
        let inner = Combo {
            name: "inner".to_string(),
            models: vec!["oc/big-pickle".to_string(), "combo/fast".to_string()],
        };
        let outer = combo(&["combo/inner", "kc/kilo-auto/free"]);
        let combos = vec![inner, outer.clone()];
        let q = combo_queue(&outer, &catalog, &combos).expect("queue");
        assert_eq!(keys(&q), ["opencode/big-pickle", "kilocode/kilo-auto/free"]);
    }

    #[test]
    fn combo_strategy_ordering() {
        let catalog = vec![
            model("big-pickle", "zen", 100),
            model("kilo-auto/free", "kilo", 100),
        ];
        let combo = Combo {
            name: "fast".to_string(),
            models: vec!["oc/big-pickle".to_string(), "kc/kilo-auto/free".to_string()],
        };
        let queue = combo_queue(&combo, &catalog, &[]).expect("queue");
        let ids = |q: &[ModelDef]| q.iter().map(model_key).collect::<Vec<_>>();
        assert_eq!(
            ids(&order_queue(queue.clone(), "fallback", 1, 1)),
            ["opencode/big-pickle", "kilocode/kilo-auto/free"]
        );
        assert_eq!(
            ids(&order_queue(queue.clone(), "round-robin", 1, 1)),
            ["kilocode/kilo-auto/free", "opencode/big-pickle"]
        );
        assert_eq!(
            ids(&order_queue(queue.clone(), "round-robin", 2, 1)),
            ["opencode/big-pickle", "kilocode/kilo-auto/free"]
        );
        // Sticky limit 3: heads a,a,a,b.
        for (rotation, head) in [
            (0, "opencode/big-pickle"),
            (2, "opencode/big-pickle"),
            (3, "kilocode/kilo-auto/free"),
        ] {
            assert_eq!(
                ids(&order_queue(queue.clone(), "sticky", rotation, 3))[0],
                head
            );
        }
    }

    #[test]
    fn retry_budget_and_backoff() {
        assert_eq!(
            retry_decision(true, 429, None, "", "", 0, 0, 15),
            Some((1000, 1000))
        );
        assert_eq!(
            retry_decision(true, 500, None, "", "", 3, 0, 15),
            Some((8000, 8000))
        );
        assert_eq!(
            retry_decision(true, 429, Some("false"), "", "", 0, 0, 15),
            None
        );
        assert_eq!(retry_decision(true, 429, None, "30", "", 0, 0, 15), None);
        assert_eq!(retry_decision(false, 429, None, "", "", 0, 0, 15), None);
    }

    #[test]
    fn cooldown_clamps() {
        let mut cooldowns = Cooldowns::new();
        cooldowns.mark_rate_limited("m", 0, 1000);
        assert_eq!(cooldowns.remaining_ms("m", 1000), 60_000);
        cooldowns.mark_rate_limited("m", 10, 1000);
        assert_eq!(cooldowns.remaining_ms("m", 1000), 1_000);
        cooldowns.mark_refused("m", 1000);
        assert!(cooldowns.is_cooling_down("m", 1000));
        assert!(!cooldowns.is_cooling_down("m", 1000 + REFUSED_COOLDOWN_MS));
    }
}
