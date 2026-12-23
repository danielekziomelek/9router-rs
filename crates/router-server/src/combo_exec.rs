//! Fusion/smart combo execution cores: pure decision and
//! body-shaping functions ported from 9router-go
//! `combo_fusion*.go` / `smart_router*.go` @`82f140b`, with
//! decolua JS `open-sse/services/combo.js` +
//! `systemoneRouter.js` @`44e0aa4` three-way checked.
//! Recorded/diffed/gated with rust-anything (see
//! `docs/PORTING.md` fusion/smart row); async drivers live
//! in the server forward path.
//!
//! Divergences classified here:
//! - Panel cap 5 + judge is Jayden's decision (2026-12-23);
//!   Go/JS fan out to every member. Beyond-cap members are
//!   skipped with a named log in the driver.
//! - JS `stream_options` strip and `input[]` flatten adopted
//!   over Go (Go panel body keeps both).
//! - Go `flattenToolHistory` shape wins over JS (tool result
//!   becomes a user turn `[Tool result]\n…`, assistant calls
//!   inline `[Call tool name(args)]`).
//! - Quorum `minPanel` clamped to panel size (JS); Go would
//!   wait for a quorum a 1-answer panel can never reach
//!   (grace never starts, hard timeout still bounds).

use std::collections::BTreeMap;

use router_translator::value::Value;

/// Panel cap (Jayden 2026-12-23): first 5 resolved members
/// in stored order, plus the judge.
pub const PANEL_CAP: usize = 5;
/// Answers needed before stragglers get a grace window.
pub const FUSION_MIN_PANEL: usize = 2;
/// Grace for stragglers once quorum is reached (ms).
pub const FUSION_GRACE_MS: i64 = 8_000;
/// Absolute panel cap (ms).
pub const FUSION_HARD_MS: i64 = 90_000;
/// Default System One router model (Go/JS default).
pub const SMART_DEFAULT_ROUTER: &str = "oc/jev-1.13-free";
/// System One evaluation bound (ms).
pub const SMART_TIMEOUT_MS: u64 = 8_000;
/// Prompt text cap sent to the classifier (chars, Go bytes
/// after trim — see `truncate_smart_state`).
pub const SMART_MAX_STATE: usize = 2_000;
/// Session pin idle TTL (ms).
pub const SMART_STICKY_TTL_MS: i64 = 2 * 60 * 60 * 1_000;
/// Sticky store ceiling; oldest quarter pruned past it.
pub const SMART_MAX_STICKY: usize = 5_000;
/// Smart Switch confidence floor default.
pub const SMART_DEFAULT_THRESHOLD: f64 = 0.8;
/// Global fallback trigger set (Go `RetryableStatusCodes`).
pub const GLOBAL_TRIGGER_CODES: [i64; 7] = [401, 402, 403, 429, 502, 503, 504];

fn obj_members(value: &Value) -> Option<&Vec<(String, Value)>> {
    match value {
        Value::Object(members) => Some(members),
        _ => None,
    }
}

fn without_keys(body: &Value, keys: &[&str]) -> Value {
    match body {
        Value::Object(members) => Value::Object(
            members
                .iter()
                .filter(|(k, _)| !keys.contains(&k.as_str()))
                .cloned()
                .collect(),
        ),
        other => other.clone(),
    }
}

fn message(role: &str, content: &str) -> Value {
    Value::Object(vec![
        ("role".to_string(), Value::from(role)),
        ("content".to_string(), Value::from(content)),
    ])
}

/// Go `flattenToolHistory`: tool turns become user prose,
/// assistant `tool_calls` inline as `[Call tool name(args)]`.
/// Non-object entries and other turns pass through verbatim.
#[must_use]
pub fn flatten_tool_history(messages: &[Value]) -> Vec<Value> {
    let mut out = Vec::with_capacity(messages.len());
    for msg in messages {
        if obj_members(msg).is_none() {
            out.push(msg.clone());
            continue;
        }
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
        let content = msg.get("content").and_then(Value::as_str).unwrap_or("");
        if role == "tool" {
            out.push(message("user", &format!("[Tool result]\n{content}")));
            continue;
        }
        if role == "assistant"
            && let Some(Value::Array(calls)) = msg.get("tool_calls")
            && !calls.is_empty()
        {
            let mut text = String::new();
            if !content.is_empty() {
                text.push_str(content);
                text.push('\n');
            }
            for call in calls {
                let function = call.get("function");
                let name = function
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let args = function
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let _ = std::fmt::Write::write_fmt(
                    &mut text,
                    format_args!("[Call tool {name}({args})]"),
                );
            }
            out.push(message("assistant", text.trim()));
            continue;
        }
        out.push(msg.clone());
    }
    out
}

/// Panel body: tools stripped, forced non-streaming, tool
/// history flattened to prose. `stream_options` strip and
/// `input[]` flatten are the JS adoptions over Go.
#[must_use]
pub fn panel_body(body: &Value) -> Value {
    let mut out = without_keys(body, &["tools", "tool_choice", "stream_options"]);
    if let Some(Value::Array(messages)) = out.get("messages").cloned() {
        out = out.with("messages", Value::Array(flatten_tool_history(&messages)));
    } else if let Some(Value::Array(input)) = out.get("input").cloned() {
        out = out.with("input", Value::Array(flatten_tool_history(&input)));
    }
    out.with("stream", Value::Bool(false))
}

/// Go `buildJudgePrompt`, byte-exact: anonymized
/// `[Source N]` panel, judge analyzes then answers.
#[must_use]
pub fn build_judge_prompt(answers: &[(String, String)]) -> String {
    let mut panel = String::new();
    for (i, (_, text)) in answers.iter().enumerate() {
        let _ =
            std::fmt::Write::write_fmt(&mut panel, format_args!("[Source {}]\n{text}\n\n", i + 1));
    }
    format!(
        "You are the JUDGE in a model-fusion panel. {} expert models independently answered the user's most recent request. Their responses are below, anonymized by source.\n\nDo NOT mention that multiple models were used, and do NOT refer to the sources. Produce ONE authoritative final answer addressed directly to the user.\n\nFirst, internally analyze the panel along these dimensions: consensus (points most sources agree on — treat as higher-confidence), contradictions (where they disagree — resolve with your own judgment), partial coverage, unique insights only one source surfaced, and blind spots every source missed. Then write the best possible final answer grounded in that analysis — more complete and correct than any single response, with no filler.\n\n=== PANEL RESPONSES ===\n{panel}=== END PANEL RESPONSES ===\n\nNow write the final answer to the user's original request.",
        answers.len()
    )
}

/// Go `appendUserTurn`: append to `messages[]`, else
/// `input[]`, else a fresh `messages[]`.
#[must_use]
pub fn append_user_turn(body: &Value, content: &str) -> Value {
    let turn = message("user", content);
    if let Some(Value::Array(messages)) = body.get("messages").cloned() {
        let mut messages = messages;
        messages.push(turn);
        return body.with("messages", Value::Array(messages));
    }
    if let Some(Value::Array(input)) = body.get("input").cloned() {
        let mut input = input;
        input.push(turn);
        return body.with("input", Value::Array(input));
    }
    body.with("messages", Value::Array(vec![turn]))
}

/// Panel answer text from a buffered leg reply: chat JSON
/// `choices[0].message.content` (string or text parts),
/// Responses `output[].content[].output_text`, or SSE
/// frames (`choices[].delta.content` accumulated, last
/// complete message wins). Empty when unparseable — the
/// leg then counts as no answer, as Go.
#[must_use]
pub fn extract_panel_text(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    if let Ok(value) = Value::parse(&text) {
        let extracted = extract_from_value(&value);
        if !extracted.is_empty() {
            return extracted;
        }
    }
    let mut streamed = String::new();
    for line in text.lines() {
        let Some(data) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(value) = Value::parse(data) else {
            continue;
        };
        if let Some(Value::Array(choices)) = value.get("choices") {
            for choice in choices {
                if let Some(delta) = choice.get("delta")
                    && let Some(part) = delta.get("content").and_then(Value::as_str)
                {
                    streamed.push_str(part);
                }
                if let Some(msg) = choice.get("message") {
                    let whole = content_text(msg.get("content"));
                    if !whole.is_empty() {
                        streamed = whole;
                    }
                }
            }
        }
        if value.get("type").and_then(Value::as_str) == Some("response.output_text.delta")
            && let Some(part) = value.get("delta").and_then(Value::as_str)
        {
            streamed.push_str(part);
        }
    }
    streamed
}

fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.as_str())
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn extract_from_value(value: &Value) -> String {
    if let Some(Value::Array(choices)) = value.get("choices")
        && let Some(first) = choices.first()
    {
        return content_text(first.get("message").and_then(|m| m.get("content")));
    }
    if let Some(Value::Array(output)) = value.get("output") {
        let mut text = String::new();
        for item in output {
            if let Some(Value::Array(parts)) = item.get("content") {
                for part in parts {
                    if part.get("type").and_then(Value::as_str) == Some("output_text")
                        && let Some(part_text) = part.get("text").and_then(Value::as_str)
                    {
                        text.push_str(part_text);
                    }
                }
            }
        }
        return text;
    }
    String::new()
}

/// Cap selection: first `cap` in stored order run, the rest
/// are returned for the driver's named skip log.
#[must_use]
pub fn select_panel<T: Clone>(members: &[T], cap: usize) -> (Vec<T>, Vec<T>) {
    let split = cap.min(members.len());
    (members[..split].to_vec(), members[split..].to_vec())
}

/// Quorum-grace collection state machine (Go `collectPanel`
/// / JS `collectPanel`), fake-clock driven: the async
/// driver feeds settle events and timer expiries, this core
/// decides when collection is done. Quorum clamps to panel
/// size (JS).
#[derive(Debug, Clone)]
pub struct PanelCollector {
    total: usize,
    min_panel: usize,
    grace_ms: i64,
    hard_deadline: i64,
    settled: usize,
    ok: usize,
    grace_deadline: Option<i64>,
}

impl PanelCollector {
    #[must_use]
    pub fn new(total: usize, min_panel: usize, grace_ms: i64, hard_ms: i64, start_ms: i64) -> Self {
        Self {
            total,
            min_panel: min_panel.max(1).min(total.max(1)),
            grace_ms,
            hard_deadline: start_ms + hard_ms,
            settled: 0,
            ok: 0,
            grace_deadline: None,
        }
    }

    /// One leg settled at `now_ms`; true when collection is
    /// complete (all settled).
    pub fn on_settled(&mut self, ok: bool, now_ms: i64) -> bool {
        self.settled += 1;
        if ok {
            self.ok += 1;
            if self.ok >= self.min_panel && self.grace_deadline.is_none() {
                self.grace_deadline = Some(now_ms + self.grace_ms);
            }
        }
        self.settled >= self.total
    }

    /// Next timer expiry the driver must wake for.
    #[must_use]
    pub fn next_deadline(&self) -> i64 {
        match self.grace_deadline {
            Some(grace) => grace.min(self.hard_deadline),
            None => self.hard_deadline,
        }
    }

    /// True when grace or hard timeout has fired by `now_ms`.
    #[must_use]
    pub fn expired(&self, now_ms: i64) -> bool {
        now_ms >= self.next_deadline()
    }

    #[must_use]
    pub fn ok_count(&self) -> usize {
        self.ok
    }
}

/// Text of a smart-state content value (Go `smartTextOf`).
fn smart_text_of(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(text) => Some(text.clone()),
                Value::Object(_) => {
                    let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
                    if matches!(kind, "text" | "input_text" | "output_text") {
                        part.get("text").and_then(Value::as_str).map(str::to_string)
                    } else {
                        None
                    }
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// Go `truncateSmartState`: trim, then cap. Go caps bytes
/// (can split UTF-8); Rust caps on a char boundary at or
/// below the cap — classified divergence, classifier input
/// only.
#[must_use]
pub fn truncate_smart_state(text: &str) -> String {
    let text = text.trim();
    if text.len() <= SMART_MAX_STATE {
        return text.to_string();
    }
    let mut end = SMART_MAX_STATE;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// Go `extractSmartPromptState`: latest user turn from
/// `messages[]` / `input[]` / string `prompt` / string
/// `input`, truncated to the classifier cap. Only this
/// latest turn leaves the router (privacy bound, Pax).
#[must_use]
pub fn extract_smart_state(body: &Value) -> String {
    if let Some(Value::Array(messages)) = body.get("messages")
        && !messages.is_empty()
    {
        for msg in messages.iter().rev() {
            if obj_members(msg).is_none() {
                continue;
            }
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
            let has_role_no_content = !role.is_empty() && msg.get("content").is_none();
            if role == "user" || !has_role_no_content {
                let text = smart_text_of(msg.get("content"));
                if !text.trim().is_empty() {
                    return truncate_smart_state(&text);
                }
            }
        }
        return truncate_smart_state(&smart_text_of(last_content(messages)));
    }
    if let Some(Value::Array(input)) = body.get("input")
        && !input.is_empty()
    {
        for msg in input.iter().rev() {
            if obj_members(msg).is_none() {
                continue;
            }
            if msg.get("type").and_then(Value::as_str) == Some("message") {
                let text = smart_text_of(msg.get("content"));
                if !text.trim().is_empty() {
                    return truncate_smart_state(&text);
                }
            }
        }
        return truncate_smart_state(&smart_text_of(last_content(input)));
    }
    if let Some(prompt) = body.get("prompt").and_then(Value::as_str)
        && !prompt.trim().is_empty()
    {
        return truncate_smart_state(prompt);
    }
    if let Some(input) = body.get("input").and_then(Value::as_str)
        && !input.trim().is_empty()
    {
        return truncate_smart_state(input);
    }
    String::new()
}

fn last_content(messages: &[Value]) -> Option<&Value> {
    let last = messages.last()?;
    if obj_members(last).is_some() {
        if let Some(content) = last.get("content") {
            return Some(content);
        }
        return last.get("text");
    }
    None
}

/// Go `buildSmartCriteria`: member ids as choice keys with
/// null descriptions, trimmed, empties dropped.
#[must_use]
pub fn build_smart_criteria(models: &[String]) -> Value {
    let mut members: Vec<(String, Value)> = Vec::new();
    for model in models {
        let trimmed = model.trim();
        if !trimmed.is_empty() && !members.iter().any(|(k, _)| k == trimmed) {
            members.push((trimmed.to_string(), Value::Null));
        }
    }
    Value::Object(members)
}

/// One parsed System One routing decision.
#[derive(Debug, Clone, PartialEq)]
pub struct SmartChoice {
    pub choice: String,
    pub confidence: Option<f64>,
    pub probabilities: BTreeMap<String, f64>,
}

/// Go `parseSmartRouteAnswer`: `answers.route` choice /
/// confidence / probabilities; empty choice is no decision.
#[must_use]
pub fn parse_smart_answer(body: &[u8]) -> Option<SmartChoice> {
    let value = Value::parse(&String::from_utf8_lossy(body)).ok()?;
    let route = value.get("answers")?.get("route")?;
    let choice = route.get("choice").and_then(Value::as_str)?.trim();
    if choice.is_empty() {
        return None;
    }
    let confidence = route.get("confidence").and_then(Value::as_f64);
    let mut probabilities = BTreeMap::new();
    if let Some(Value::Object(probs)) = route.get("probabilities") {
        for (key, prob) in probs {
            if let Some(n) = prob.as_f64() {
                probabilities.insert(key.clone(), n);
            }
        }
    }
    Some(SmartChoice {
        choice: choice.to_string(),
        confidence,
        probabilities,
    })
}

/// Go `orderModelsBySmartChoice`: choice first, rest by
/// probability descending, stable on ties and on missing
/// probabilities; choice outside the combo changes nothing.
#[must_use]
pub fn order_by_smart_choice(models: &[String], choice: Option<&SmartChoice>) -> Vec<String> {
    let out = models.to_vec();
    let Some(choice) = choice else {
        return out;
    };
    if out.len() <= 1 || !out.contains(&choice.choice) {
        return out;
    }
    let mut others: Vec<String> = out
        .iter()
        .filter(|m| *m != &choice.choice)
        .cloned()
        .collect();
    if !choice.probabilities.is_empty() {
        // Insertion sort, Go parity: ties keep relative order.
        for i in 1..others.len() {
            let mut j = i;
            while j > 0
                && choice.probabilities.get(&others[j]).copied().unwrap_or(0.0)
                    > choice
                        .probabilities
                        .get(&others[j - 1])
                        .copied()
                        .unwrap_or(0.0)
            {
                others.swap(j, j - 1);
                j -= 1;
            }
        }
    }
    let mut ordered = vec![choice.choice.clone()];
    ordered.extend(others);
    ordered
}

/// Go `smartSwitchThreshold` ladder.
#[must_use]
pub fn smart_threshold(policy: &str, custom: Option<f64>) -> f64 {
    let policy = policy.trim().to_lowercase();
    let threshold = custom.unwrap_or(0.0);
    match policy.as_str() {
        "custom" => {
            if threshold > 0.0 {
                return threshold;
            }
        }
        "smart-switch-70" => return 0.7,
        "smart-switch-90" => return 0.9,
        _ => {
            if (policy.starts_with("smart-switch") || policy == "smart" || policy.is_empty())
                && threshold > 0.0
            {
                return threshold;
            }
        }
    }
    SMART_DEFAULT_THRESHOLD
}

/// Session pin store (Go `smart_router_sticky.go`): key
/// `combo:session`, TTL 2h, cap 5000, prune expired then
/// oldest quarter. Clock injected.
#[derive(Debug, Default)]
pub struct SmartSticky {
    entries: BTreeMap<String, (String, i64)>,
}

impl SmartSticky {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn key(combo: &str, session: &str) -> String {
        format!("{combo}:{session}")
    }

    /// Pinned model when live and still a combo member;
    /// expired or departed pins are dropped. Refreshes
    /// last-used on hit (Go parity).
    pub fn get(&mut self, combo: &str, session: &str, models: &[String], now_ms: i64) -> String {
        if combo.is_empty() || session.is_empty() || models.is_empty() {
            return String::new();
        }
        let key = Self::key(combo, session);
        let Some((model, last_used)) = self.entries.get(&key).cloned() else {
            return String::new();
        };
        if now_ms - last_used > SMART_STICKY_TTL_MS || !models.contains(&model) {
            self.entries.remove(&key);
            return String::new();
        }
        self.entries.insert(key, (model.clone(), now_ms));
        model
    }

    pub fn set(&mut self, combo: &str, session: &str, model: &str, now_ms: i64) {
        if combo.is_empty() || session.is_empty() || model.is_empty() {
            return;
        }
        self.prune(now_ms);
        self.entries
            .insert(Self::key(combo, session), (model.to_string(), now_ms));
    }

    /// Drop one session's pin, or every pin of a combo when
    /// `session` is empty; empty combo clears all (Go).
    pub fn clear(&mut self, combo: &str, session: &str) {
        if combo.is_empty() {
            self.entries.clear();
            return;
        }
        if !session.is_empty() {
            self.entries.remove(&Self::key(combo, session));
            return;
        }
        let prefix = format!("{combo}:");
        self.entries.retain(|key, _| !key.starts_with(&prefix));
    }

    fn prune(&mut self, now_ms: i64) {
        if self.entries.len() < SMART_MAX_STICKY {
            return;
        }
        self.entries
            .retain(|_, (_, last_used)| now_ms - *last_used <= SMART_STICKY_TTL_MS);
        if self.entries.len() < SMART_MAX_STICKY {
            return;
        }
        let mut aged: Vec<(String, i64)> = self
            .entries
            .iter()
            .map(|(key, (_, last_used))| (key.clone(), *last_used))
            .collect();
        aged.sort_by_key(|(_, last_used)| *last_used);
        let drop = aged.len() / 4;
        for (key, _) in aged.into_iter().take(drop) {
            self.entries.remove(&key);
        }
    }

    /// Raw insert with explicit last-used, for recording
    /// replay and prune fixtures.
    #[doc(hidden)]
    pub fn insert_raw(&mut self, combo: &str, session: &str, model: &str, last_used_ms: i64) {
        self.entries
            .insert(Self::key(combo, session), (model.to_string(), last_used_ms));
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Caller session id: Go `SessionHeaderKeys` priority,
/// trimmed, then body `metadata.session_id`, then Claude
/// `metadata.user_id` session extraction.
#[must_use]
pub fn session_id(headers: &BTreeMap<String, String>, body: &Value) -> String {
    for key in [
        "commandcode-session-id",
        "x-claude-code-session-id",
        "x-session-id",
        "session-id",
        "session_id",
        "x-amp-thread-id",
        "x-opencode-session",
        "x-opencode-session-id",
        "x-session-affinity",
        "x-deepseek-harness-session-id",
        "agent-session-id",
    ] {
        if let Some(value) = headers.get(key) {
            let value = value.trim();
            if !value.is_empty() {
                return value.to_string();
            }
        }
    }
    if let Some(metadata) = body.get("metadata") {
        if let Some(sid) = metadata.get("session_id").and_then(Value::as_str)
            && !sid.is_empty()
        {
            return sid.to_string();
        }
        if let Some(user_id) = metadata.get("user_id").and_then(Value::as_str) {
            return claude_session_from_user_id(user_id);
        }
    }
    String::new()
}

/// Claude Code `metadata.user_id` carries a JSON object
/// with `session_id`, or a bare id; a `claude:` prefix
/// (any case) is stripped and the result trimmed (Go
/// `extractClaudeSessionIdFromUserId`).
fn claude_session_from_user_id(user_id: &str) -> String {
    if user_id.is_empty() {
        return String::new();
    }
    if user_id.starts_with('{') {
        return match Value::parse(user_id) {
            Ok(value) => clean_claude_session(
                value
                    .get("session_id")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            ),
            Err(_) => String::new(),
        };
    }
    clean_claude_session(user_id)
}

fn clean_claude_session(session_id: &str) -> String {
    let stripped = if session_id.len() >= 7 && session_id[..7].eq_ignore_ascii_case("claude:") {
        &session_id[7..]
    } else {
        session_id
    };
    stripped.trim().to_string()
}

/// Custom-prompt prefix injection (Go tokensaver
/// `InjectPrefixSystemPrompt`): dispatch on wire shape —
/// Claude-native or a top-level `system` field takes the
/// Anthropic slot (string merged, block array prepended,
/// absent set); `instructions`/`input[]` takes the Responses
/// slot (instructions string merged, else first typed
/// system/developer item gets an `input_text` block prepended
/// with bare-string content upgraded, else a new system item);
/// else chat `messages[]` first system/developer string turn
/// merged or a new system turn prepended. Already-present
/// text is a no-op. Returns `(body, injected)`.
#[must_use]
#[allow(clippy::too_many_lines)] // wire-shape dispatch mirrors Go slots
pub fn inject_prefix_system(body: &Value, text: &str, claude_native: bool) -> (Value, bool) {
    if text.trim().is_empty() || !matches!(body, Value::Object(_)) {
        return (body.clone(), false);
    }
    if claude_native || body.get("system").is_some() {
        return match body.get("system").cloned() {
            Some(Value::String(current)) => match join_prefix(&current, text) {
                Some(merged) => (body.with("system", Value::from(merged.as_str())), true),
                None => (body.clone(), false),
            },
            Some(Value::Array(blocks)) => {
                let carried = blocks.iter().any(|block| {
                    block
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|t| t.contains(text))
                });
                if carried {
                    return (body.clone(), false);
                }
                let mut next = vec![Value::Object(vec![
                    ("type".to_string(), Value::from("text")),
                    ("text".to_string(), Value::from(text)),
                ])];
                next.extend(blocks);
                (body.with("system", Value::Array(next)), true)
            }
            None | Some(Value::Null | Value::Undefined) => {
                (body.with("system", Value::from(text)), true)
            }
            Some(_) => (body.clone(), false),
        };
    }
    let input_is_array = matches!(body.get("input"), Some(Value::Array(_)));
    if body.get("instructions").is_some() || input_is_array {
        if let Some(Value::String(current)) = body.get("instructions").cloned() {
            return match join_prefix(&current, text) {
                Some(merged) => (
                    body.with("instructions", Value::from(merged.as_str())),
                    true,
                ),
                None => (body.clone(), false),
            };
        }
        let Some(Value::Array(items)) = body.get("input").cloned() else {
            return (body.clone(), false);
        };
        let mut items = items;
        for item in &mut items {
            let typed_message = item.get("type").and_then(Value::as_str) == Some("message");
            let role = item.get("role").and_then(Value::as_str).unwrap_or("");
            if typed_message && matches!(role, "system" | "developer") {
                if responses_content_has_prompt(item.get("content"), text) {
                    return (body.clone(), false);
                }
                let block = input_text_block(text);
                let content = match item.get("content").cloned() {
                    Some(Value::String(current)) => {
                        Value::Array(vec![block, input_text_block(&current)])
                    }
                    Some(Value::Array(blocks)) => {
                        let mut next = vec![block];
                        next.extend(blocks);
                        Value::Array(next)
                    }
                    _ => Value::Array(vec![block]),
                };
                *item = item.with("content", content);
                return (body.with("input", Value::Array(items)), true);
            }
        }
        items.insert(
            0,
            Value::Object(vec![
                ("type".to_string(), Value::from("message")),
                ("role".to_string(), Value::from("system")),
                (
                    "content".to_string(),
                    Value::Array(vec![input_text_block(text)]),
                ),
            ]),
        );
        return (body.with("input", Value::Array(items)), true);
    }
    let Some(Value::Array(messages)) = body.get("messages").cloned() else {
        return (body.clone(), false);
    };
    let mut messages = messages;
    for msg in &mut messages {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
        if matches!(role, "system" | "developer")
            && let Some(current) = msg
                .get("content")
                .and_then(Value::as_str)
                .map(str::to_string)
        {
            return match join_prefix(&current, text) {
                Some(merged) => {
                    *msg = msg.with("content", Value::from(merged.as_str()));
                    (body.with("messages", Value::Array(messages)), true)
                }
                None => (body.clone(), false),
            };
        }
    }
    messages.insert(0, message("system", text));
    (body.with("messages", Value::Array(messages)), true)
}

fn input_text_block(text: &str) -> Value {
    Value::Object(vec![
        ("type".to_string(), Value::from("input_text")),
        ("text".to_string(), Value::from(text)),
    ])
}

/// Go `hasPrompt`: exact or `\n\n`-segment equality, not
/// substring (Responses slot only).
fn responses_content_has_prompt(content: Option<&Value>, text: &str) -> bool {
    fn has_prompt(haystack: &str, prompt: &str) -> bool {
        !haystack.is_empty()
            && !prompt.is_empty()
            && haystack.split("\n\n").any(|segment| segment == prompt)
    }
    match content {
        Some(Value::String(current)) => has_prompt(current, text),
        Some(Value::Array(blocks)) => blocks.iter().any(|block| {
            block
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|t| has_prompt(t, text))
        }),
        _ => false,
    }
}

fn join_prefix(current: &str, text: &str) -> Option<String> {
    if current.contains(text) {
        return None;
    }
    if current.is_empty() {
        Some(text.to_string())
    } else {
        Some(format!("{text}\n\n{current}"))
    }
}

/// Effective fallback trigger set (Go `FallbackTriggerSet`):
/// a valid non-empty per-combo override replaces the global
/// set wholesale (widen or narrow); absent/empty/invalid
/// fails open to global.
#[must_use]
pub fn fallback_trigger_set(override_codes: Option<&[i64]>) -> Vec<i64> {
    match override_codes {
        Some(codes) if !codes.is_empty() => {
            let mut set: Vec<i64> = Vec::new();
            for code in codes {
                if !set.contains(code) {
                    set.push(*code);
                }
            }
            set
        }
        _ => GLOBAL_TRIGGER_CODES.to_vec(),
    }
}

/// Whether a combo member failure advances to the next
/// member under the trigger set: 5xx always advances
/// (bansos transient semantics kept); 4xx advances only
/// when listed. Without an override the caller keeps the
/// recorded transient classification — this core governs
/// the override case and the recorded trigger table.
#[must_use]
pub fn trigger_advances(status: i64, triggers: &[i64]) -> bool {
    status >= 500 || triggers.contains(&status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Value {
        Value::parse(text).expect("parse")
    }

    #[test]
    fn flatten_and_panel_body() {
        let body = parse(
            r#"{"model":"combo/x","stream":true,"tools":[{"type":"function"}],"tool_choice":"auto","stream_options":{"include_usage":true},"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"checking","tool_calls":[{"function":{"name":"read","arguments":"{\"p\":1}"}}]},{"role":"tool","content":"file body"}]}"#,
        );
        let panel = panel_body(&body);
        let text = panel.to_json_string();
        assert!(!text.contains("\"tools\""), "{text}");
        assert!(!text.contains("stream_options"), "{text}");
        assert!(text.contains(r#""stream":false"#), "{text}");
        assert!(text.contains("[Call tool read({\\\"p\\\":1})]"), "{text}");
        assert!(text.contains("[Tool result]\\nfile body"), "{text}");
        // input[] flatten (JS adoption).
        let body = parse(r#"{"input":[{"role":"tool","content":"r"}]}"#);
        assert!(
            panel_body(&body)
                .to_json_string()
                .contains("[Tool result]\\nr")
        );
    }

    #[test]
    fn judge_prompt_and_append() {
        let prompt = build_judge_prompt(&[
            ("a".to_string(), "first".to_string()),
            ("b".to_string(), "second".to_string()),
        ]);
        assert!(prompt.contains("2 expert models"), "{prompt}");
        assert!(
            prompt.contains("[Source 1]\nfirst\n\n[Source 2]\nsecond\n\n=== END"),
            "{prompt}"
        );
        let body = parse(r#"{"messages":[{"role":"user","content":"hi"}]}"#);
        let judged = append_user_turn(&body, &prompt);
        assert_eq!(
            judged.get("messages").map(|m| match m {
                Value::Array(items) => items.len(),
                _ => 0,
            }),
            Some(2)
        );
        let body = parse(r#"{"input":[{"role":"user","content":"hi"}]}"#);
        assert!(append_user_turn(&body, "j").get("input").is_some());
        let body = parse(r#"{"model":"x"}"#);
        assert!(append_user_turn(&body, "j").get("messages").is_some());
    }

    #[test]
    fn extract_text_shapes() {
        assert_eq!(
            extract_panel_text(br#"{"choices":[{"message":{"content":"hello"}}]}"#),
            "hello"
        );
        assert_eq!(
            extract_panel_text(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"he\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"llo\"}}]}\n\ndata: [DONE]\n\n"
            ),
            "hello"
        );
        assert_eq!(
            extract_panel_text(
                br#"{"output":[{"type":"message","content":[{"type":"output_text","text":"resp"}]}]}"#
            ),
            "resp"
        );
        assert_eq!(extract_panel_text(b"not json"), "");
        assert_eq!(extract_panel_text(br#"{"choices":[]}"#), "");
    }

    #[test]
    fn cap_and_collector_fake_clock() {
        let members: Vec<i64> = (0..7).collect();
        let (panel, skipped) = select_panel(&members, PANEL_CAP);
        assert_eq!(panel, [0, 1, 2, 3, 4]);
        assert_eq!(skipped, [5, 6]);
        // Quorum at 2nd success starts 8s grace; hard 90s.
        let mut collector =
            PanelCollector::new(5, FUSION_MIN_PANEL, FUSION_GRACE_MS, FUSION_HARD_MS, 0);
        assert!(!collector.on_settled(true, 1_000));
        assert_eq!(collector.next_deadline(), FUSION_HARD_MS);
        assert!(!collector.on_settled(false, 2_000));
        assert!(!collector.on_settled(true, 3_000));
        assert_eq!(collector.next_deadline(), 11_000);
        assert!(!collector.expired(10_999));
        assert!(collector.expired(11_000));
        // All settled completes before timers.
        let mut collector = PanelCollector::new(2, 2, FUSION_GRACE_MS, FUSION_HARD_MS, 0);
        assert!(!collector.on_settled(true, 0));
        assert!(collector.on_settled(true, 0));
        // Quorum clamps to panel size (JS).
        let mut collector = PanelCollector::new(1, 2, FUSION_GRACE_MS, FUSION_HARD_MS, 0);
        assert!(collector.on_settled(true, 5));
        assert_eq!(collector.ok_count(), 1);
    }

    #[test]
    fn smart_cores() {
        let body = parse(
            r#"{"messages":[{"role":"user","content":"first"},{"role":"assistant","content":"a"},{"role":"user","content":[{"type":"text","text":"latest"},{"type":"image_url","image_url":{}}]}]}"#,
        );
        assert_eq!(extract_smart_state(&body), "latest");
        let body = parse(r#"{"input":"  string prompt  "}"#);
        assert_eq!(extract_smart_state(&body), "string prompt");
        let long = "x".repeat(3_000);
        assert_eq!(truncate_smart_state(&long).len(), SMART_MAX_STATE);
        let criteria = build_smart_criteria(&[" a ".to_string(), String::new(), "b".to_string()]);
        assert_eq!(criteria.to_json_string(), r#"{"a":null,"b":null}"#);
        let choice = parse_smart_answer(
            br#"{"answers":{"route":{"choice":"b","confidence":0.9,"probabilities":{"a":0.1,"b":0.9,"c":0.5}}}}"#,
        )
        .expect("choice");
        assert_eq!(
            order_by_smart_choice(
                &["a".to_string(), "b".to_string(), "c".to_string()],
                Some(&choice)
            ),
            ["b", "c", "a"]
        );
        // Outside choice: unchanged.
        let outside = SmartChoice {
            choice: "zzz".to_string(),
            confidence: None,
            probabilities: BTreeMap::new(),
        };
        assert_eq!(
            order_by_smart_choice(&["a".to_string(), "b".to_string()], Some(&outside)),
            ["a", "b"]
        );
        assert!(parse_smart_answer(br#"{"answers":{"route":{"choice":""}}}"#).is_none());
        assert!((smart_threshold("smart-switch-70", None) - 0.7).abs() < 1e-12);
        assert!((smart_threshold("smart-switch-90", None) - 0.9).abs() < 1e-12);
        assert!((smart_threshold("custom", Some(0.55)) - 0.55).abs() < 1e-12);
        assert!((smart_threshold("", None) - 0.8).abs() < 1e-12);
        assert!((smart_threshold("smart", Some(0.6)) - 0.6).abs() < 1e-12);
    }

    #[test]
    fn sticky_ttl_prune_clear() {
        let models = vec!["a".to_string(), "b".to_string()];
        let mut sticky = SmartSticky::new();
        sticky.set("combo", "s1", "a", 0);
        assert_eq!(sticky.get("combo", "s1", &models, 1_000), "a");
        // Departed model invalidates.
        assert_eq!(sticky.get("combo", "s1", &["b".to_string()], 2_000), "");
        sticky.set("combo", "s1", "a", 0);
        assert_eq!(
            sticky.get("combo", "s1", &models, SMART_STICKY_TTL_MS + 1),
            ""
        );
        // Cap prune: expired first, then oldest quarter.
        let mut sticky = SmartSticky::new();
        for i in 0..SMART_MAX_STICKY {
            sticky.entries.insert(
                format!("c:s{i}"),
                ("a".to_string(), i64::try_from(i).unwrap_or(0)),
            );
        }
        sticky.set("c", "new", "a", 10_000);
        assert!(sticky.len() <= SMART_MAX_STICKY - SMART_MAX_STICKY / 4 + 1);
        assert_eq!(sticky.get("c", "new", &models, 10_001), "a");
        sticky.clear("c", "");
        assert!(sticky.is_empty());
    }

    #[test]
    fn session_and_custom_prompt_and_triggers() {
        let headers = BTreeMap::from([
            ("x-session-id".to_string(), "  sess-1 ".to_string()),
            ("x-opencode-session".to_string(), "sess-2".to_string()),
        ]);
        assert_eq!(session_id(&headers, &parse("{}")), "sess-1");
        let body = parse(r#"{"metadata":{"session_id":"meta-1"}}"#);
        assert_eq!(session_id(&BTreeMap::new(), &body), "meta-1");
        let body = parse(r#"{"metadata":{"user_id":"claude:abc"}}"#);
        assert_eq!(session_id(&BTreeMap::new(), &body), "abc");

        let body = parse(
            r#"{"messages":[{"role":"system","content":"base"},{"role":"user","content":"hi"}]}"#,
        );
        let (next, did) = inject_prefix_system(&body, "custom", false);
        assert!(did);
        assert!(next.to_json_string().contains("custom\\n\\nbase"));
        let (_, did) = inject_prefix_system(&next, "custom", false);
        assert!(!did, "already present is a no-op");
        let body = parse(r#"{"system":"base","messages":[]}"#);
        let (next, did) = inject_prefix_system(&body, "custom", false);
        assert!(
            did && next
                .to_json_string()
                .contains("\"system\":\"custom\\n\\nbase\"")
        );
        let body = parse(r#"{"messages":[{"role":"user","content":"hi"}]}"#);
        let (next, did) = inject_prefix_system(&body, "custom", false);
        assert!(
            did && next
                .to_json_string()
                .contains(r#"{"role":"system","content":"custom"}"#)
        );

        assert_eq!(fallback_trigger_set(None), GLOBAL_TRIGGER_CODES.to_vec());
        assert_eq!(
            fallback_trigger_set(Some(&[])),
            GLOBAL_TRIGGER_CODES.to_vec()
        );
        assert_eq!(fallback_trigger_set(Some(&[400, 418, 400])), [400, 418]);
        assert!(trigger_advances(400, &[400]));
        assert!(!trigger_advances(429, &[400]), "narrowed set drops 429");
        assert!(trigger_advances(500, &[400]));
    }
}
