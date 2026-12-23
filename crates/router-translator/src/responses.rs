//! Responses encode/decode (non-stream) plus the chat/responses turn
//! parsers: translator sub-unit A.
//!
//! Ported from [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
//! `internal/protocols` (`ChatToResponsesBody`, `ResponsesToChatJson`,
//! `RenderResponse`, `ExtractReasoningText`, `SanitizeChatBody`,
//! `ParseChatTurn`, `ParseResponsesTurn`, `ToChatResponse`) under
//! rust-anything (`porting/README.md`). Stream
//! encoders/decoders and the Anthropic translators are sub-unit B
//! ([`crate::stream`], [`crate::anthropic`]).
//!
//! The helpers mirror the Go original's `jsonv` semantics exactly,
//! including its quirks: `undefined` is an object
//! (`{"$undefined":true}`) for kind checks, property access is
//! object-only (arrays expose nothing), and `With` on a non-object
//! drops everything but the new member. Minted ids (`call_…`,
//! `msg_…`, `resp_…`) and `created`/`created_at` fallbacks are
//! nondeterministic in the original; recording normalized them to
//! placeholders preserving distinctness.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::value::Value;

// ---------- jsonv-shaped helpers ----------

pub(crate) fn is_undef(value: &Value) -> bool {
    match value {
        Value::Undefined => true,
        Value::Object(members) => {
            members.len() == 1 && members[0].0 == "$undefined" && members[0].1 == Value::Bool(true)
        }
        _ => false,
    }
}

pub(crate) fn is_obj(value: &Value) -> bool {
    matches!(value, Value::Object(_) | Value::Undefined)
}

pub(crate) fn is_arr(value: &Value) -> bool {
    matches!(value, Value::Array(_))
}

pub(crate) fn get(value: &Value, key: &str) -> Value {
    match value {
        Value::Object(_) => value.get(key).cloned().unwrap_or(Value::Undefined),
        Value::Undefined if key == "$undefined" => Value::Bool(true),
        _ => Value::Undefined,
    }
}

pub(crate) fn has(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(_) => value.get(key).is_some(),
        Value::Undefined => key == "$undefined",
        _ => false,
    }
}

pub(crate) fn members(value: &Value) -> Vec<(String, Value)> {
    match value {
        Value::Object(members) => members.clone(),
        Value::Undefined => vec![("$undefined".to_string(), Value::Bool(true))],
        _ => Vec::new(),
    }
}

pub(crate) fn items(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items.clone(),
        _ => Vec::new(),
    }
}

/// jsonv `With`: existing key keeps its position (first match
/// replaced), new key appends; on a non-object only the new member
/// survives (an `undefined` keeps its `$undefined` member first).
pub(crate) fn with(value: &Value, key: &str, new: Value) -> Value {
    let mut out = members(value);
    if let Some(slot) = out.iter_mut().find(|(k, _)| k == key) {
        slot.1 = new;
    } else {
        out.push((key.to_string(), new));
    }
    Value::Object(out)
}

pub(crate) fn obj(members: Vec<(String, Value)>) -> Value {
    Value::Object(members)
}

pub(crate) fn mem(key: &str, value: Value) -> (String, Value) {
    (key.to_string(), value)
}

pub(crate) fn str_val(s: &str) -> Value {
    Value::String(s.to_string())
}

pub(crate) fn as_str(value: &Value) -> Option<&str> {
    value.as_str()
}

pub(crate) fn str_or<'a>(value: &'a Value, default: &'a str) -> &'a str {
    value.as_str().unwrap_or(default)
}

pub(crate) fn nullish(value: &Value) -> bool {
    matches!(value, Value::Null) || is_undef(value)
}

pub(crate) fn coalesce(a: Value, b: Value) -> Value {
    if nullish(&a) { b } else { a }
}

pub(crate) fn is_num(value: &Value) -> bool {
    matches!(value, Value::Number(_))
}

pub(crate) fn num_val(value: &Value) -> f64 {
    value.as_f64().unwrap_or(0.0)
}

/// JS truthiness, as the Go original's `truthy` (undefined is an
/// object kind but falsy).
pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Undefined => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(_) => {
            // Go checks AsFloat's ok: an overflowing literal
            // (1e999) parses to +Inf with an error, so it is falsy.
            let f = num_val(value);
            f != 0.0 && f.is_finite()
        }
        Value::Array(_) => true,
        Value::Object(_) => !is_undef(value),
    }
}

/// `jsonv.Parse` success shape: the value, or `None` on error.
pub(crate) fn parse_json(text: &str) -> Option<Value> {
    Value::parse(text).ok()
}

/// JS string length in UTF-16 code units.
pub(crate) fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// JS `String.prototype.slice` over UTF-16 units (lone surrogates
/// from a split pair become U+FFFD, as Go's `utf16.Decode`).
pub(crate) fn js_slice(s: &str, start: i64, end: i64) -> String {
    let units: Vec<u16> = s.encode_utf16().collect();
    let n = i64::try_from(units.len()).unwrap_or(i64::MAX);
    let mut start = start;
    let mut end = end;
    if start < 0 {
        start = (n + start).max(0);
    }
    if end < 0 {
        end = (n + end).max(0);
    }
    start = start.min(n);
    end = end.min(n);
    if end < start {
        end = start;
    }
    let start = usize::try_from(start).unwrap_or(0);
    let end = usize::try_from(end).unwrap_or(0);
    String::from_utf16_lossy(&units[start..end])
}

/// `Date.now().toString(36)`.
pub(crate) fn now_base36() -> String {
    base36_of(now_milli())
}

/// JS `JSON.stringify` for JSON-shaped values, as the Go original:
/// undefined members drop, undefined array items become `null`, and
/// U+2028/U+2029 come back unescaped.
pub(crate) fn js_stringify(value: &Value) -> String {
    if is_undef(value) {
        return "undefined".to_string();
    }
    strip_undef(value)
        .to_json_string()
        .replace("\\u2028", "\u{2028}")
        .replace("\\u2029", "\u{2029}")
}

pub(crate) fn strip_undef(value: &Value) -> Value {
    match value {
        Value::Object(_) => {
            if is_undef(value) {
                return value.clone();
            }
            obj(members(value)
                .into_iter()
                .filter(|(_, v)| !is_undef(v))
                .map(|(k, v)| (k, strip_undef(&v)))
                .collect())
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| {
                    if is_undef(item) {
                        Value::Null
                    } else {
                        strip_undef(item)
                    }
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

/// JS `String.prototype.trim` character set, as the Go original.
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| {
        matches!(
            c,
            ' ' | '\t'
                | '\n'
                | '\u{b}'
                | '\u{c}'
                | '\r'
                | '\u{a0}'
                | '\u{feff}'
                | '\u{1680}'
                | '\u{2000}'
                ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
        )
    })
}

/// JS template-string coercion `` `${v}` ``, as the Go original.
pub(crate) fn js_template(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(literal) => literal.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Undefined => "undefined".to_string(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if nullish(item) {
                    String::new()
                } else {
                    js_template(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => {
            if is_undef(value) {
                "undefined".to_string()
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

pub(crate) fn err_result(msg: &str) -> Value {
    obj(vec![
        mem("ok", Value::Bool(false)),
        mem("error", str_val(msg)),
    ])
}

/// Go `int64(float64)` on `amd64`/`arm64`: out-of-range and `NaN` convert
/// to `i64::MIN` (the indefinite value), unlike Rust's saturating
/// `as`.
pub(crate) fn go_int64(f: f64) -> i64 {
    if f.is_nan() || f >= 9_223_372_036_854_775_808.0 || f < -9_223_372_036_854_775_808.0 {
        i64::MIN
    } else {
        #[allow(clippy::cast_possible_truncation)]
        {
            f as i64
        }
    }
}

pub(crate) fn now_milli() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

static MINT_SEQ: AtomicU64 = AtomicU64::new(0);

/// `n` base36 chars from a splitmix64 stream seeded by time + a
/// process counter. The Go original slices `Math.random().toString(36)`
/// (usually `n` chars, occasionally fewer when the float terminates);
/// the shape is the same and recording normalized the values.
pub(crate) fn base36_rand(n: usize) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let seed = (now_milli().cast_unsigned())
        ^ MINT_SEQ
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut state = seed;
    let mut out = String::with_capacity(n);
    for _ in 0..n {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        out.push(DIGITS[(z % 36) as usize] as char);
    }
    out
}

pub(crate) fn random_id(prefix: &str) -> String {
    format!("{prefix}_{}", base36_rand(10))
}

pub(crate) fn base36_of(mut n: i64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_string();
    }
    let negative = n < 0;
    let mut out = Vec::new();
    while n != 0 {
        out.push(DIGITS[usize::try_from((n % 36).unsigned_abs()).unwrap_or(0)]);
        n /= 36;
    }
    if negative {
        out.push(b'-');
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

// ---------- openai-chat ----------

/// Strip thinking-control fields and `thought` message members;
/// downgrade `developer` to `system` when unsupported.
///
/// # Errors
/// The recorded `TypeError` when `body` is neither object nor array.
pub fn sanitize_chat_body(body: &Value, supports_developer_role: bool) -> Result<Value, String> {
    if !is_obj(body) && !is_arr(body) {
        return Err(format!(
            "TypeError: Cannot use 'in' operator to search for 'preserve_thinking' in {}",
            js_template(body)
        ));
    }
    let mut out = body.clone();
    let mut modified = false;
    for field in [
        "preserve_thinking",
        "chat_template_kwargs",
        "enable_thinking",
    ] {
        if has(&out, field) {
            out = obj(members(&out)
                .into_iter()
                .filter(|(k, _)| k != field)
                .collect());
            modified = true;
        }
    }
    let messages = get(&out, "messages");
    if !is_arr(&messages) {
        return Ok(if modified { out } else { body.clone() });
    }
    let mut messages_modified = false;
    let mut new_messages = Vec::new();
    for m in items(&messages) {
        if !is_obj(&m) && !is_arr(&m) {
            new_messages.push(m);
            continue;
        }
        let mut next = m.clone();
        if has(&next, "thought") {
            next = obj(members(&next)
                .into_iter()
                .filter(|(k, _)| k != "thought")
                .collect());
            messages_modified = true;
        }
        if !supports_developer_role && str_or(&get(&m, "role"), "") == "developer" {
            next = with(&next, "role", str_val("system"));
            messages_modified = true;
        }
        new_messages.push(next);
    }
    if messages_modified {
        out = with(&out, "messages", Value::Array(new_messages));
        modified = true;
    }
    Ok(if modified { out } else { body.clone() })
}

// ---------- responses-upstream ----------

fn text_of(content: &Value) -> String {
    if let Some(s) = as_str(content) {
        return s.to_string();
    }
    if !is_arr(content) {
        return String::new();
    }
    let mut out = String::new();
    for part in items(content) {
        if let Some(t) = as_str(&get(&part, "text")) {
            out.push_str(t);
        }
    }
    out
}

fn input_parts(content: &Value, role: &str) -> Vec<Value> {
    let text_type = if role == "assistant" {
        "output_text"
    } else {
        "input_text"
    };
    if let Some(s) = as_str(content) {
        return vec![obj(vec![
            mem("type", str_val(text_type)),
            mem("text", str_val(s)),
        ])];
    }
    if !is_arr(content) {
        return Vec::new();
    }
    let mut parts = Vec::new();
    for part in items(content) {
        let part_type = str_or(&get(&part, "type"), "").to_string();
        if part_type == "image_url" {
            let image_url = get(&part, "image_url");
            let url = if as_str(&image_url).is_some() {
                image_url
            } else {
                get(&image_url, "url")
            };
            if let Some(s) = as_str(&url) {
                parts.push(obj(vec![
                    mem("type", str_val("input_image")),
                    mem("image_url", str_val(s)),
                ]));
            }
            continue;
        }
        if part_type == "file" || part_type == "input_file" {
            let file = coalesce(get(&part, "file"), part.clone());
            let mut file_members = vec![mem("type", str_val("input_file"))];
            for key in ["file_id", "file_data", "filename"] {
                if let Some(s) = as_str(&get(&file, key)) {
                    file_members.push(mem(key, str_val(s)));
                }
            }
            parts.push(obj(file_members));
            continue;
        }
        if let Some(t) = as_str(&get(&part, "text")) {
            parts.push(obj(vec![
                mem("type", str_val(text_type)),
                mem("text", str_val(t)),
            ]));
        }
    }
    parts
}

/// Encode a chat-completions body as a Responses request body.
#[must_use]
#[allow(clippy::too_many_lines)] // one recorded encode pass
pub fn chat_to_responses_body(chat_body: &Value, model_id: &str) -> Value {
    let messages = if is_arr(&get(chat_body, "messages")) {
        items(&get(chat_body, "messages"))
    } else {
        Vec::new()
    };
    let mut instructions: Vec<String> = Vec::new();
    let mut input: Vec<Value> = Vec::new();
    for m in &messages {
        let role = str_or(&get(m, "role"), "\0").to_string();
        if role == "system" || role == "developer" {
            let text = text_of(&get(m, "content"));
            if !text.is_empty() {
                instructions.push(text);
            }
            continue;
        }
        if role == "tool" {
            let call_id = coalesce(get(m, "tool_call_id"), str_val(&random_id("call")));
            input.push(obj(vec![
                mem("type", str_val("function_call_output")),
                mem("call_id", call_id),
                mem("output", str_val(&text_of(&get(m, "content")))),
            ]));
            continue;
        }
        if role == "assistant"
            && is_arr(&get(m, "tool_calls"))
            && !items(&get(m, "tool_calls")).is_empty()
        {
            let text = text_of(&get(m, "content"));
            if !text.is_empty() {
                input.push(obj(vec![
                    mem("role", str_val("assistant")),
                    mem(
                        "content",
                        Value::Array(vec![obj(vec![
                            mem("type", str_val("output_text")),
                            mem("text", str_val(&text)),
                        ])]),
                    ),
                ]));
            }
            for tc in items(&get(m, "tool_calls")) {
                input.push(obj(vec![
                    mem("type", str_val("function_call")),
                    mem(
                        "call_id",
                        coalesce(get(&tc, "id"), str_val(&random_id("call"))),
                    ),
                    mem(
                        "name",
                        coalesce(get(&get(&tc, "function"), "name"), str_val("tool")),
                    ),
                    mem(
                        "arguments",
                        coalesce(get(&get(&tc, "function"), "arguments"), str_val("{}")),
                    ),
                ]));
            }
            continue;
        }
        let parts = input_parts(&get(m, "content"), &role);
        if !parts.is_empty() {
            let role_val = coalesce(get(m, "role"), str_val("user"));
            input.push(obj(vec![
                mem("role", role_val),
                mem("content", Value::Array(parts)),
            ]));
        }
    }
    let mut body = obj(vec![
        mem("model", str_val(model_id)),
        mem("input", Value::Array(input)),
    ]);
    if !instructions.is_empty() {
        body = with(&body, "instructions", str_val(&instructions.join("\n\n")));
    }
    let max_tokens = coalesce(
        get(chat_body, "max_completion_tokens"),
        get(chat_body, "max_tokens"),
    );
    if is_num(&max_tokens) {
        body = with(&body, "max_output_tokens", max_tokens);
    }
    if is_num(&get(chat_body, "temperature")) {
        body = with(&body, "temperature", get(chat_body, "temperature"));
    }
    if is_num(&get(chat_body, "top_p")) {
        body = with(&body, "top_p", get(chat_body, "top_p"));
    }
    if get(chat_body, "stream").as_bool() == Some(true) {
        body = with(&body, "stream", Value::Bool(true));
    }
    // The CLI carries prompt_cache_key=<root session> on Responses
    // requests; the gate fingerprints that field set.
    let key = get(chat_body, "prompt_cache_key");
    if !str_or(&key, "").is_empty() {
        body = with(&body, "prompt_cache_key", key);
    }
    let tools = get(chat_body, "tools");
    if is_arr(&tools) && !items(&tools).is_empty() {
        let out: Vec<Value> = items(&tools)
            .iter()
            .map(|t| {
                let function = get(t, "function");
                obj(vec![
                    mem("type", str_val("function")),
                    mem("name", coalesce(get(&function, "name"), get(t, "name"))),
                    mem(
                        "description",
                        coalesce(get(&function, "description"), get(t, "description")),
                    ),
                    mem(
                        "parameters",
                        coalesce(get(&function, "parameters"), get(t, "parameters")),
                    ),
                ])
            })
            .collect();
        body = with(&body, "tools", Value::Array(out));
    }
    if has(chat_body, "tool_choice") && !is_undef(&get(chat_body, "tool_choice")) {
        let tc = get(chat_body, "tool_choice");
        if str_or(&get(&tc, "type"), "") == "function" {
            body = with(
                &body,
                "tool_choice",
                obj(vec![
                    mem("type", str_val("function")),
                    mem(
                        "name",
                        coalesce(get(&get(&tc, "function"), "name"), get(&tc, "name")),
                    ),
                ]),
            );
        } else {
            body = with(&body, "tool_choice", tc);
        }
    }
    body
}

fn usage_total(usage: &Value, in_tok: &Value, out_tok: &Value) -> Value {
    let total = get(usage, "total_tokens");
    if !nullish(&total) {
        return total;
    }
    let sum = num_val(in_tok) + num_val(out_tok);
    #[allow(clippy::float_cmp)] // exact trunc check, as the original
    if sum == sum.trunc() {
        Value::from(go_int64(sum))
    } else {
        Value::float_js(sum)
    }
}

/// Decode a Responses response body into a chat completion.
#[must_use]
pub fn responses_to_chat_json(resp: &Value, model_id: &str) -> Value {
    let output = if is_arr(&get(resp, "output")) {
        items(&get(resp, "output"))
    } else {
        Vec::new()
    };
    let mut text = String::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    for item in &output {
        match str_or(&get(item, "type"), "") {
            "message" => text.push_str(&text_of(&get(item, "content"))),
            "function_call" => {
                let args = match as_str(&get(item, "arguments")) {
                    Some(s) => str_val(s),
                    None => str_val("{}"),
                };
                tool_calls.push(obj(vec![
                    mem(
                        "id",
                        coalesce(
                            coalesce(get(item, "call_id"), get(item, "id")),
                            str_val(&random_id("call")),
                        ),
                    ),
                    mem("type", str_val("function")),
                    mem(
                        "function",
                        obj(vec![
                            mem("name", coalesce(get(item, "name"), str_val("tool"))),
                            mem("arguments", args),
                        ]),
                    ),
                ]));
            }
            _ => {}
        }
    }
    let finish = if !tool_calls.is_empty() {
        "tool_calls"
    } else if str_or(&get(resp, "status"), "") == "incomplete" {
        "length"
    } else {
        "stop"
    };
    let usage = coalesce(get(resp, "usage"), obj(Vec::new()));
    let cached = coalesce(
        get(&get(&usage, "input_tokens_details"), "cached_tokens"),
        get(&get(&usage, "prompt_tokens_details"), "cached_tokens"),
    );
    let mut message = obj(vec![
        mem("role", str_val("assistant")),
        mem("content", str_val(&text)),
    ]);
    if !tool_calls.is_empty() {
        message = with(&message, "tool_calls", Value::Array(tool_calls));
    }
    let in_tok = coalesce(get(&usage, "input_tokens"), Value::from(0_i64));
    let out_tok = coalesce(get(&usage, "output_tokens"), Value::from(0_i64));
    let total = usage_total(&usage, &in_tok, &out_tok);
    let mut usage_out = obj(vec![
        mem("prompt_tokens", in_tok),
        mem("completion_tokens", out_tok),
        mem("total_tokens", total),
    ]);
    if is_num(&cached) {
        usage_out = with(
            &usage_out,
            "prompt_tokens_details",
            obj(vec![mem("cached_tokens", cached)]),
        );
    }
    #[allow(clippy::cast_precision_loss)]
    let created = coalesce(
        get(resp, "created_at"),
        Value::from(go_int64(now_milli() as f64 / 1000.0)),
    );
    obj(vec![
        mem(
            "id",
            coalesce(get(resp, "id"), str_val(&random_id("chatcmpl"))),
        ),
        mem("object", str_val("chat.completion")),
        mem("created", created),
        mem("model", str_val(model_id)),
        mem(
            "choices",
            Value::Array(vec![obj(vec![
                mem("index", Value::from(0_i64)),
                mem("message", message),
                mem("finish_reason", str_val(finish)),
            ])]),
        ),
        mem("usage", usage_out),
    ])
}

/// Re-shape a non-streaming upstream Responses JSON body into the
/// chat completion the daemon expects (`ToChatResponse`).
#[must_use]
pub fn to_chat_response(resp: &Value, model: &str) -> Value {
    responses_to_chat_json(resp, model)
}

// ---------- responses ----------

/// Pull the usable answer text out of a message's reasoning fields:
/// text after an answer marker when present, else the last
/// paragraph.
#[must_use]
pub fn extract_reasoning_text(message: &Value) -> String {
    if !is_obj(message) {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(s) = as_str(&get(message, "reasoning"))
        && !s.is_empty()
    {
        parts.push(s.to_string());
    }
    let details = get(message, "reasoning_details");
    if is_arr(&details) {
        for detail in items(&details) {
            if let Some(s) = as_str(&get(&detail, "text"))
                && !s.is_empty()
            {
                parts.push(s.to_string());
            }
        }
    }
    let raw = js_trim(&parts.join("\n\n")).to_string();
    if raw.is_empty() {
        return String::new();
    }
    let markers = [
        "\nanswer:",
        "answer is",
        "\njawaban:",
        "the answer is",
        "answear is",
        "conclusion:",
        "\nfinal answer",
    ];
    let lower = raw.to_lowercase();
    for marker in markers {
        if let Some(idx) = lower.find(marker) {
            // Byte index into the lowercased text, applied to the
            // original exactly as the Go original does; lossy
            // conversion stands in for Go's invalid-UTF-8 bytes when
            // lowercasing changed byte lengths before the marker.
            let rest = raw.as_bytes().get(idx + marker.len()..).unwrap_or(&[]);
            let slice = js_trim(&String::from_utf8_lossy(rest)).to_string();
            if !slice.is_empty() {
                return slice;
            }
        }
    }
    let paragraphs: Vec<&str> = split_paragraphs(&raw)
        .into_iter()
        .map(js_trim)
        .filter(|p| !p.is_empty())
        .collect();
    match paragraphs.last() {
        Some(last) => (*last).to_string(),
        None => raw,
    }
}

/// Split on the Go regexp `\n\s*\n` (`\s` = `[\t\n\f\r ]`).
fn split_paragraphs(raw: &str) -> Vec<&str> {
    let bytes = raw.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            // Greedy `\n\s*\n`: the match runs from this newline
            // through the last newline of the whitespace run.
            let mut j = i + 1;
            let mut last_newline = None;
            while j < bytes.len() && matches!(bytes[j], b'\t' | b'\n' | b'\x0c' | b'\r' | b' ') {
                if bytes[j] == b'\n' {
                    last_newline = Some(j);
                }
                j += 1;
            }
            if let Some(end) = last_newline {
                parts.push(&raw[start..i]);
                start = end + 1;
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    parts.push(&raw[start..]);
    parts
}

static RESP_SEQ: AtomicI64 = AtomicI64::new(0);

/// The shared `respSeq` counter (`RenderResponse` and the Responses
/// stream encoder mint `resp_…` ids from it).
pub(crate) fn next_resp_seq() -> i64 {
    RESP_SEQ.fetch_add(1, Ordering::Relaxed) + 1
}

/// Render a chat completion as a Responses response object.
#[must_use]
#[allow(clippy::too_many_lines)] // one response-object assembly, Go-shaped
pub fn render_response(chat_json: &Value, model: &str) -> Value {
    let choices = get(chat_json, "choices");
    let choice = if is_arr(&choices) && !items(&choices).is_empty() {
        coalesce(items(&choices)[0].clone(), obj(Vec::new()))
    } else {
        obj(Vec::new())
    };
    let message = coalesce(get(&choice, "message"), obj(Vec::new()));
    let direct = str_or(&get(&message, "content"), "").to_string();
    let tool_calls = if is_arr(&get(&message, "tool_calls")) {
        items(&get(&message, "tool_calls"))
    } else {
        Vec::new()
    };
    let text = if direct.is_empty() && tool_calls.is_empty() {
        extract_reasoning_text(&message)
    } else {
        direct
    };
    let mut output: Vec<Value> = Vec::new();
    if !text.is_empty() {
        output.push(obj(vec![
            mem("type", str_val("message")),
            mem("status", str_val("completed")),
            mem("id", str_val(&format!("msg_{}", base36_rand(8)))),
            mem("role", str_val("assistant")),
            mem(
                "content",
                Value::Array(vec![obj(vec![
                    mem("type", str_val("output_text")),
                    mem("text", str_val(&text)),
                    mem("annotations", Value::Array(Vec::new())),
                ])]),
            ),
        ]));
    }
    for tc in &tool_calls {
        output.push(obj(vec![
            mem("type", str_val("function_call")),
            mem("status", str_val("completed")),
            mem("id", str_val(&format!("fc_{}", base36_rand(8)))),
            mem(
                "call_id",
                coalesce(get(tc, "id"), str_val(&format!("call_{}", base36_rand(8)))),
            ),
            mem(
                "name",
                coalesce(get(&get(tc, "function"), "name"), str_val("tool")),
            ),
            mem(
                "arguments",
                coalesce(get(&get(tc, "function"), "arguments"), str_val("{}")),
            ),
        ]));
    }
    // Usage twin: Go ChatResponseToResponses replays through the
    // stream translator, so non-stream usage is the stream
    // toResponsesUsage shape (details, cache-write fold, zero
    // prompt/completion/cached members), not a bare triple.
    let usage = coalesce(get(chat_json, "usage"), obj(Vec::new()));
    let in_tok = go_int64(get(&usage, "prompt_tokens").as_f64().unwrap_or(0.0));
    let out_tok = go_int64(get(&usage, "completion_tokens").as_f64().unwrap_or(0.0));
    let usage = crate::stream::responses_usage(in_tok, out_tok, &usage);
    let seq = next_resp_seq();
    let id = format!("resp_{}{}", base36_of(now_milli()), base36_of(seq));
    #[allow(clippy::cast_precision_loss)]
    let created_at = go_int64(now_milli() as f64 / 1000.0);
    // Go applyFinishReasonIncomplete: length/content_filter
    // turns are incomplete, not completed.
    let finish_val = get(&choice, "finish_reason");
    let finish = str_or(&finish_val, "");
    let incomplete_reason = match finish {
        "length" => Some("max_output_tokens"),
        "content_filter" => Some("content_filter"),
        _ => None,
    };
    let mut members = vec![
        mem("id", str_val(&id)),
        mem("object", str_val("response")),
        mem("created_at", Value::from(created_at)),
        mem("model", str_val(model)),
        mem(
            "status",
            str_val(if incomplete_reason.is_some() {
                "incomplete"
            } else {
                "completed"
            }),
        ),
    ];
    if let Some(reason) = incomplete_reason {
        members.push(mem(
            "incomplete_details",
            obj(vec![mem("reason", str_val(reason))]),
        ));
    }
    members.push(mem("output", Value::Array(output)));
    members.push(mem("parallel_tool_calls", Value::Bool(true)));
    members.push(mem("usage", usage));
    obj(members)
}

// ---------- ParseResponsesTurn ----------

fn responses_instructions(instructions: &Value) -> Option<String> {
    if let Some(s) = as_str(instructions)
        && !js_trim(s).is_empty()
    {
        return Some(s.to_string());
    }
    if is_arr(instructions) {
        let mut out = String::new();
        for item in items(instructions) {
            if (is_obj(&item) || is_arr(&item)) && has(&item, "text") {
                out.push_str(&js_template(&get(&item, "text")));
            }
        }
        if !js_trim(&out).is_empty() {
            return Some(out);
        }
    }
    None
}

fn responses_effort(reasoning: &Value) -> Option<String> {
    if (is_obj(reasoning) || is_arr(reasoning)) && has(reasoning, "effort") {
        let effort_value = get(reasoning, "effort");
        let effort = str_or(&effort_value, "");
        // Go forwards any effort string ("none", unknown).
        if !effort.is_empty() {
            return Some(effort.to_string());
        }
    }
    None
}

#[allow(clippy::items_after_statements)]
fn responses_tools_to_internal(tools: &Value) -> Option<Value> {
    if !is_arr(tools) {
        return None;
    }
    fn collect(tools: &[Value], out: &mut Vec<Value>) {
        for t in tools {
            if !is_obj(t) {
                continue;
            }
            match str_or(&get(t, "type"), "") {
                "namespace" => {
                    for key in ["tools", "functions", "items"] {
                        if is_arr(&get(t, key)) {
                            collect(&items(&get(t, key)), out);
                        }
                    }
                }
                "custom" => {
                    // Go convertResponsesTool strips `functions.`
                    // and drops blank names.
                    let name = as_str(&get(t, "name")).unwrap_or("").to_string();
                    let name = name.strip_prefix("functions.").unwrap_or(&name);
                    if name.trim().is_empty() {
                        continue;
                    }
                    let mut tool = obj(vec![mem("name", str_val(name))]);
                    let desc = as_str(&get(t, "description")).unwrap_or("").to_string();
                    let desc = desc.as_str();
                    tool = with(
                        &tool,
                        "description",
                        str_val(&format!("{desc} (custom tool: pass input as a string)")),
                    );
                    tool = with(
                        &tool,
                        "parameters",
                        obj(vec![
                            mem("type", str_val("object")),
                            mem(
                                "properties",
                                obj(vec![mem(
                                    "input",
                                    obj(vec![mem("type", str_val("string"))]),
                                )]),
                            ),
                        ]),
                    );
                    out.push(tool);
                }
                "function" => {
                    // Flat or already-chat {function:{...}} shape.
                    // (is_obj counts undefined as object; a missing
                    // `function` member must stay flat.)
                    let chat_shaped = matches!(get(t, "function"), Value::Object(_));
                    let inner = if chat_shaped {
                        get(t, "function")
                    } else {
                        t.clone()
                    };
                    let name = as_str(&get(&inner, "name")).unwrap_or("").to_string();
                    // Go strips `functions.` on flat declarations;
                    // already-chat tools pass through verbatim.
                    let name = if chat_shaped {
                        name.as_str()
                    } else {
                        name.strip_prefix("functions.").unwrap_or(&name)
                    };
                    if name.trim().is_empty() {
                        continue;
                    }
                    let mut tool = obj(vec![mem("name", str_val(name))]);
                    if let Some(description) = as_str(&get(&inner, "description")) {
                        tool = with(&tool, "description", str_val(description));
                    }
                    let mut params = coalesce(get(&inner, "parameters"), obj(Vec::new()));
                    if !is_obj(&params) || str_or(&get(&params, "type"), "") != "object" {
                        params = obj(vec![
                            mem("type", str_val("object")),
                            mem("properties", obj(Vec::new())),
                        ]);
                    } else if !has(&params, "properties") {
                        params = with(&params, "properties", obj(Vec::new()));
                    }
                    tool = with(&tool, "parameters", params);
                    if let Some(strict) = get(&inner, "strict").as_bool() {
                        tool = with(&tool, "strict", Value::Bool(strict));
                    }
                    out.push(tool);
                }
                _ => {}
            }
        }
    }
    let mut out: Vec<Value> = Vec::new();
    collect(&items(tools), &mut out);
    if out.is_empty() {
        None
    } else {
        Some(Value::Array(out))
    }
}

fn reasoning_item_text(item: &Value) -> String {
    let texts = |parts: &Value| -> Vec<String> {
        let mut out = Vec::new();
        if is_arr(parts) {
            for part in items(parts) {
                if let Some(s) = as_str(&get(&part, "text"))
                    && !s.is_empty()
                {
                    out.push(s.to_string());
                }
            }
        }
        out
    };
    // Go: summary text wins over content text.
    let mut content = texts(&get(item, "summary"));
    if content.is_empty() {
        content = texts(&get(item, "content"));
    }
    content.join("\n")
}

fn resp_blocks_to_text(blocks: &[Value]) -> String {
    blocks
        .iter()
        .filter_map(|b| match str_or(&get(b, "type"), "") {
            "text" => as_str(&get(b, "text")).map(str::to_string),
            "image_url" => Some("[image]".to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Last member wins, as in Go's decoded-JSON maps.
fn last_member<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(members) => members.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

/// Go `convertResponsesContent` @`82f140b`: a string passes
/// through; a part array converts `input_text`/`output_text` to
/// chat text parts (text verbatim, `null` when absent) and
/// `input_image` to `image_url` (`image_url`, else `file_id`,
/// else `""`; `detail` else `"auto"`), and forwards every other
/// part untouched (`null` parts become `{}` in Go's map slice).
/// Anything else — scalar, object, or an array holding a
/// non-object part, which Go's `[]map[string]any` decode refuses
/// — is forwarded as-is; missing content is `null`.
fn responses_content(content: &Value) -> Value {
    let Value::Array(parts) = content else {
        return if matches!(content, Value::Undefined) {
            Value::Null
        } else {
            content.clone()
        };
    };
    if !parts
        .iter()
        .all(|part| matches!(part, Value::Object(_) | Value::Null))
    {
        return content.clone();
    }
    Value::Array(
        parts
            .iter()
            .map(|part| {
                if matches!(part, Value::Null) {
                    return obj(Vec::new());
                }
                match last_member(part, "type").and_then(Value::as_str) {
                    Some("input_text" | "output_text") => obj(vec![
                        mem("type", str_val("text")),
                        mem(
                            "text",
                            last_member(part, "text").cloned().unwrap_or(Value::Null),
                        ),
                    ]),
                    Some("input_image") => {
                        let mut url = last_member(part, "image_url")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if url.is_empty()
                            && let Some(file_id) =
                                last_member(part, "file_id").and_then(Value::as_str)
                        {
                            url = file_id;
                        }
                        let detail = last_member(part, "detail")
                            .and_then(Value::as_str)
                            .filter(|d| !d.is_empty())
                            .unwrap_or("auto");
                        obj(vec![
                            mem("type", str_val("image_url")),
                            mem(
                                "image_url",
                                obj(vec![
                                    mem("url", str_val(url)),
                                    mem("detail", str_val(detail)),
                                ]),
                            ),
                        ])
                    }
                    _ => part.clone(),
                }
            })
            .collect(),
    )
}

const SKIPPED_INPUT_ITEMS: [&str; 5] = [
    "item_reference",
    "web_search_call",
    "file_search_call",
    "computer_call",
    "image_generation_call",
];

/// Go `responsesItemLacksRole` @`82f140b` (`LiteLLM` rule): malformed
/// when role is missing, null or empty and the item is either a
/// typed message, or a typeless item carrying content. Typed tool
/// calls/results, reasoning and role-only items keep their handling;
/// a non-string role is refused by the shape gate above, never
/// forwarded upstream.
fn responses_item_lacks_role(item: &Value) -> bool {
    if !matches!(item, Value::Object(_)) {
        return false;
    }
    if let Some(role) = item.get("role")
        && !matches!(role, Value::Null)
        && role.as_str() != Some("")
    {
        return false;
    }
    if let Some(item_type) = item.get("type")
        && !matches!(item_type, Value::Null)
    {
        return item_type.as_str() == Some("message");
    }
    item.get("content").is_some()
}

/// Go `markCustomTool` @`82f140b`: strip `functions.`, dedup
/// preserving first-seen order (history, then body tools, then
/// `additional_tools` — `consumeItems` runs before `applyTools`).
fn mark_custom_tool(names: &mut Vec<String>, name: &str) {
    let name = name.strip_prefix("functions.").unwrap_or(name);
    if !name.is_empty() && !names.iter().any(|n| n == name) {
        names.push(name.to_string());
    }
}

/// Go `applyTools`/`unpackTool`/`convertResponsesTool` custom-name
/// collection @`82f140b`: namespace children unpack depth-first
/// (`tools`, then `functions`, then `items`); a declaration
/// carrying a `function` member is already chat-shaped and never
/// marks, even when typed `custom`; blank names never mark.
/// Duplicate keys are last-wins, as in Go's decoded maps.
fn collect_custom_tool_names(tools: &[Value], names: &mut Vec<String>) {
    for tool in tools {
        if !matches!(tool, Value::Object(_)) {
            continue;
        }
        let tool_type = last_member(tool, "type").and_then(Value::as_str);
        if tool_type == Some("namespace") {
            for key in ["tools", "functions", "items"] {
                if let Some(Value::Array(sub)) = last_member(tool, key) {
                    collect_custom_tool_names(sub, names);
                }
            }
            continue;
        }
        if last_member(tool, "function").is_some() || tool_type != Some("custom") {
            continue;
        }
        let name = last_member(tool, "name")
            .and_then(Value::as_str)
            .unwrap_or("");
        let name = name.strip_prefix("functions.").unwrap_or(name);
        if !name.trim().is_empty() {
            mark_custom_tool(names, name);
        }
    }
}

/// Go `consumeItems` result: lowered messages, the raw
/// `additional_tools` declarations the input carried (appended
/// after body tools by `applyTools`), and the custom tool names
/// history marked (`custom_tool_call`, or a `functions.`-prefixed
/// `function_call`).
struct ResponsesInputLowering {
    messages: Vec<Value>,
    additional_tools: Vec<Value>,
    custom_tool_names: Vec<String>,
}

/// Go `normalizeResponsesInput` shape gate @`82f140b`, fail-closed:
/// Go decodes array items into the typed `ResponsesInputItem`
/// struct and, on any shape error (input neither string nor
/// array, non-object item, non-string typed field, malformed
/// `summary`/`tools`), returns the original body unconverted —
/// the fail-open remainder. Here the same shapes reject locally
/// (400 via the handler) and are never forwarded unconverted,
/// the missing-role slice's documented divergence pattern.
/// `null` decodes to Go's zero value everywhere, so it passes;
/// duplicate keys are last-wins, as in Go's decode.
fn responses_input_shape_error(input: &Value) -> Option<String> {
    fn string_field(item: &Value, i: usize, field: &str) -> Option<String> {
        match last_member(item, field) {
            Some(value) if !matches!(value, Value::Null | Value::String(_)) => {
                Some(format!("responses input[{i}].{field} must be a string"))
            }
            _ => None,
        }
    }
    let Value::Array(items) = input else {
        return match input {
            Value::String(_) => None,
            _ => Some("responses input must be a string or array".to_string()),
        };
    };
    for (i, item) in items.iter().enumerate() {
        match item {
            Value::Null => continue,
            Value::Object(_) => {}
            _ => return Some(format!("responses input[{i}] must be an object")),
        }
        for field in [
            "type",
            "role",
            "name",
            "call_id",
            "arguments",
            "encrypted_content",
        ] {
            if let Some(err) = string_field(item, i, field) {
                return Some(err);
            }
        }
        if let Some(summary) = last_member(item, "summary")
            && !matches!(summary, Value::Null)
        {
            let Value::Array(parts) = summary else {
                return Some(format!("responses input[{i}].summary must be an array"));
            };
            for (j, part) in parts.iter().enumerate() {
                match part {
                    Value::Null => continue,
                    Value::Object(_) => {}
                    _ => {
                        return Some(format!(
                            "responses input[{i}].summary[{j}] must be an object"
                        ));
                    }
                }
                for field in ["type", "text"] {
                    if let Some(value) = last_member(part, field)
                        && !matches!(value, Value::Null | Value::String(_))
                    {
                        return Some(format!(
                            "responses input[{i}].summary[{j}].{field} must be a string"
                        ));
                    }
                }
            }
        }
        if let Some(tools) = last_member(item, "tools")
            && !matches!(tools, Value::Null)
        {
            let Value::Array(declared) = tools else {
                return Some(format!("responses input[{i}].tools must be an array"));
            };
            for (j, tool) in declared.iter().enumerate() {
                if !matches!(tool, Value::Null | Value::Object(_)) {
                    return Some(format!("responses input[{i}].tools[{j}] must be an object"));
                }
            }
        }
    }
    None
}

#[allow(clippy::too_many_lines)] // one recorded conversion pass
fn responses_input_to_messages(input: &Value) -> Result<ResponsesInputLowering, String> {
    if let Some(err) = responses_input_shape_error(input) {
        return Err(err);
    }
    // Go `rejectResponsesMissingRole`: array form only, first
    // offending index named, before any conversion.
    if let Value::Array(input_items) = input {
        for (i, item) in input_items.iter().enumerate() {
            if responses_item_lacks_role(item) {
                return Err(format!(
                    "missing message role: Missing required parameter: 'input[{i}].role'"
                ));
            }
        }
    }
    let input_items: Vec<Value> = if let Some(s) = as_str(input) {
        // Go: blank input becomes "..." (upstream rejects empty).
        let text = if s.trim().is_empty() { "..." } else { s };
        vec![obj(vec![
            mem("role", str_val("user")),
            mem("content", str_val(text)),
        ])]
    } else if is_arr(input) {
        let items = items(input);
        if items.is_empty() {
            vec![obj(vec![
                mem("role", str_val("user")),
                mem("content", str_val("...")),
            ])]
        } else {
            items
        }
    } else {
        vec![input.clone()]
    };

    let mut messages: Vec<Value> = Vec::new();
    let mut additional_tools: Vec<Value> = Vec::new();
    let mut custom_tool_names: Vec<String> = Vec::new();
    // Reasoning items precede the assistant output they belong to;
    // the encrypted blob rides along as continuity data (Go
    // `reasoningEnc`, last non-empty wins), never as visible text.
    let mut thinking = String::new();
    let mut encrypted = String::new();
    for item in &input_items {
        // Go: a null item decodes to the zero item and matches
        // no consumeItems case — skipped, not refused.
        if matches!(item, Value::Null) {
            continue;
        }
        if !is_obj(item) && !is_arr(item) {
            return Err("unsupported responses input item".to_string());
        }
        let item_type = str_or(&get(item, "type"), "").to_string();
        if SKIPPED_INPUT_ITEMS.contains(&item_type.as_str()) {
            continue;
        }
        // Go consumeItems: a typeless item with neither role nor
        // content matches no case and is skipped, not refused.
        if matches!(item, Value::Object(_))
            && (!has(item, "type") || matches!(get(item, "type"), Value::Null))
            && !has(item, "content")
            && matches!(as_str(&get(item, "role")), None | Some(""))
        {
            continue;
        }
        if item_type == "additional_tools" {
            // Go appends item.Tools verbatim; conversion (and
            // nameless/hosted drops) happens with body tools.
            if is_arr(&get(item, "tools")) {
                additional_tools.extend(items(&get(item, "tools")));
            }
            continue;
        }
        if item_type == "reasoning" {
            if let Some(blob) = as_str(&get(item, "encrypted_content"))
                && !blob.is_empty()
            {
                encrypted = blob.to_string();
            }
            let text = reasoning_item_text(item);
            if !text.is_empty() {
                if thinking.is_empty() {
                    thinking = text;
                } else {
                    thinking.push('\n');
                    thinking.push_str(&text);
                }
            }
            continue;
        }
        if item_type == "function_call_output" || item_type == "custom_tool_call_output" {
            let call_id = as_str(&get(item, "call_id")).unwrap_or("").to_string();
            let content = match as_str(&get(item, "output")) {
                Some(s) => s.to_string(),
                None if nullish(&get(item, "output")) => String::new(),
                None => js_stringify(&get(item, "output")),
            };
            messages.push(obj(vec![
                mem("role", str_val("tool")),
                mem("toolCallId", str_val(&call_id)),
                mem("content", str_val(&content)),
            ]));
            continue;
        }
        if item_type == "function_call" || item_type == "custom_tool_call" {
            let call_id = as_str(&get(item, "call_id")).unwrap_or("").to_string();
            let raw_name = as_str(&get(item, "name")).unwrap_or("").to_string();
            let raw_name = raw_name.as_str();
            let name = raw_name
                .strip_prefix("functions.")
                .unwrap_or(raw_name)
                .to_string();
            // Go consumeToolCall: a blank name is skipped, and a
            // custom call (or `functions.`-prefixed function call)
            // marks the name custom for the reply conversion.
            if name.trim().is_empty() {
                continue;
            }
            if item_type == "custom_tool_call" || raw_name.starts_with("functions.") {
                mark_custom_tool(&mut custom_tool_names, &name);
            }
            let arguments = if item_type == "custom_tool_call" {
                // Go wraps custom input as {"input": …}.
                let input = get(item, "input");
                if let Some(s) = as_str(&input) {
                    js_stringify(&obj(vec![mem("input", str_val(s))]))
                } else {
                    js_stringify(&obj(vec![mem("input", input)]))
                }
            } else if let Some(s) = as_str(&get(item, "arguments")) {
                s.to_string()
            } else {
                js_stringify(&coalesce(get(item, "arguments"), obj(Vec::new())))
            };
            let call = obj(vec![
                mem("id", str_val(&call_id)),
                mem("name", str_val(&name)),
                mem("arguments", str_val(&arguments)),
            ]);
            // Go flushAssistant: consecutive calls collapse into
            // one assistant turn, but a call after an assistant
            // message starts a new turn.
            let merge = messages.last().is_some_and(|last| {
                str_or(&get(last, "role"), "") == "assistant" && is_arr(&get(last, "toolCalls"))
            });
            if merge {
                let last = messages.last().cloned().unwrap_or(Value::Null);
                let mut existing = if is_arr(&get(&last, "toolCalls")) {
                    items(&get(&last, "toolCalls"))
                } else {
                    Vec::new()
                };
                existing.push(call);
                let idx = messages.len() - 1;
                messages[idx] = with(&last, "toolCalls", Value::Array(existing));
            } else {
                messages.push(obj(vec![
                    mem("role", str_val("assistant")),
                    mem("toolCalls", Value::Array(vec![call])),
                    mem("content", str_val("")),
                ]));
            }
            if !merge {
                // Go attachReasoning runs only when the assistant
                // turn is created; reasoning between calls of one
                // turn stays buffered for the next assistant turn.
                claim_thinking(&mut messages, &mut thinking, &mut encrypted);
            }
            continue;
        }

        let Some(role) = as_str(&get(item, "role")).map(str::to_string) else {
            return Err("responses input item missing role".to_string());
        };
        let content = responses_content(&get(item, "content"));
        if role == "tool" {
            thinking.clear();
            encrypted.clear();
            let call_id = as_str(&get(item, "tool_call_id"))
                .unwrap_or("unknown")
                .to_string();
            let text = match &content {
                Value::String(s) => s.clone(),
                Value::Array(blocks) => resp_blocks_to_text(blocks),
                Value::Null => String::new(),
                other => js_stringify(other),
            };
            messages.push(obj(vec![
                mem("role", str_val("tool")),
                mem("toolCallId", str_val(&call_id)),
                mem("content", str_val(&text)),
            ]));
            continue;
        }
        let is_assistant = role == "assistant";
        messages.push(obj(vec![
            mem("role", str_val(&role)),
            mem("content", content),
        ]));
        if is_assistant {
            claim_thinking(&mut messages, &mut thinking, &mut encrypted);
        } else {
            // Go discardReasoning: a non-assistant turn drops the
            // buffered reasoning instead of inheriting it later.
            thinking.clear();
            encrypted.clear();
        }
    }
    Ok(ResponsesInputLowering {
        messages,
        additional_tools,
        custom_tool_names,
    })
}

fn claim_thinking(messages: &mut [Value], thinking: &mut String, encrypted: &mut String) {
    if thinking.is_empty() && encrypted.is_empty() {
        return;
    }
    let idx = messages.len() - 1;
    if !thinking.is_empty() {
        let claimed = match as_str(&get(&messages[idx], "thinking")) {
            Some(existing) if !existing.is_empty() => format!("{existing}\n{thinking}"),
            _ => thinking.clone(),
        };
        messages[idx] = with(&messages[idx].clone(), "thinking", str_val(&claimed));
        thinking.clear();
    }
    if !encrypted.is_empty() {
        messages[idx] = with(
            &messages[idx].clone(),
            "encryptedContent",
            str_val(encrypted),
        );
        encrypted.clear();
    }
}

/// Validate a Responses request turn and convert its input to
/// internal messages: `{ok, value:{model, system?, messages, tools?,
/// customToolNames?, maxTokens?, reasoningEffort?, stream}}` or
/// `{ok:false, error}`. `customToolNames` is translator-only
/// threading for the reply encoder; it never reaches a provider.
#[must_use]
#[allow(clippy::too_many_lines)] // one recorded conversion pass
pub fn parse_responses_turn(body: &Value) -> Value {
    if !is_obj(body) && !is_arr(body) {
        return err_result("request body must be a JSON object");
    }
    let model = str_or(&get(body, "model"), "").to_string();
    if model.is_empty() {
        return err_result("missing required field: model");
    }
    if !has(body, "input") {
        return err_result("missing required field: input");
    }
    let ResponsesInputLowering {
        messages,
        additional_tools,
        mut custom_tool_names,
    } = match responses_input_to_messages(&get(body, "input")) {
        Ok(lowering) => lowering,
        Err(msg) => return err_result(&msg),
    };
    // Go CustomToolNames threading: declarations mark after
    // history, body tools before additional_tools, and the
    // allowed_tools filter below cannot unmark a name. The names
    // travel on the turn only — never into the provider body.
    if let Value::Array(declared) = get(body, "tools") {
        collect_custom_tool_names(&declared, &mut custom_tool_names);
    }
    collect_custom_tool_names(&additional_tools, &mut custom_tool_names);
    let mut value = obj(vec![mem("model", str_val(&model))]);
    if let Some(system) = responses_instructions(&get(body, "instructions")) {
        value = with(&value, "system", str_val(&system));
    }
    value = with(&value, "messages", Value::Array(messages));
    // Go applyTools: body tools first, then additional_tools,
    // converted together before the allowed_tools filter.
    let mut tools = responses_tools_to_internal(&get(body, "tools"));
    if !additional_tools.is_empty()
        && let Some(extra) = responses_tools_to_internal(&Value::Array(additional_tools))
    {
        let mut merged = tools.as_ref().map_or_default(items);
        merged.extend(items(&extra));
        tools = Some(Value::Array(merged));
    }
    // Go allowed_tools: fail-closed filter + mode mapping.
    let choice = get(body, "tool_choice");
    let mut tool_choice: Option<Value> = None;
    if is_obj(&choice) && str_or(&get(&choice, "type"), "") == "allowed_tools" {
        let allowed: Vec<String> = items(&get(&choice, "tools"))
            .iter()
            .filter_map(|t| as_str(&get(t, "name")).map(str::to_string))
            .collect();
        let kept: Vec<Value> = tools
            .as_ref()
            .map_or_default(items)
            .into_iter()
            .filter(|t| allowed.iter().any(|a| a == str_or(&get(t, "name"), "")))
            .collect();
        if kept.is_empty() {
            return err_result("allowed_tools matched no declared tool");
        }
        tools = Some(Value::Array(kept));
        tool_choice = Some(str_val(match str_or(&get(&choice, "mode"), "") {
            "none" => "none",
            "any" | "required" => "required",
            _ => "auto",
        }));
    } else if has(body, "tool_choice") {
        // Hosted pin relaxes to auto; others pass through.
        let hosted = is_obj(&choice)
            && !matches!(
                str_or(&get(&choice, "type"), ""),
                "function" | "auto" | "none" | "required" | ""
            );
        tool_choice = Some(if hosted {
            str_val("auto")
        } else {
            choice.clone()
        });
    }
    if let Some(tools) = tools {
        value = with(&value, "tools", tools);
    }
    if !custom_tool_names.is_empty() {
        value = with(
            &value,
            "customToolNames",
            Value::Array(custom_tool_names.iter().map(|name| str_val(name)).collect()),
        );
    }
    if let Some(tc) = tool_choice {
        value = with(&value, "toolChoice", tc);
    }
    // Chat-safe envelope passthrough (Go spreads envelope;
    // store/previous_response_id/metadata stripped here so
    // they cannot leak into the Zen gate transform).
    let mut passthrough: Vec<(String, Value)> = Vec::new();
    for key in [
        "temperature",
        "top_p",
        "parallel_tool_calls",
        "text",
        "service_tier",
        "max_completion_tokens",
    ] {
        if has(body, key) {
            passthrough.push(mem(key, get(body, key)));
        }
    }
    if !passthrough.is_empty() {
        value = with(&value, "passthrough", obj(passthrough));
    }
    if is_num(&get(body, "max_output_tokens")) {
        value = with(&value, "maxTokens", get(body, "max_output_tokens"));
    }
    if let Some(effort) = responses_effort(&get(body, "reasoning")) {
        value = with(&value, "reasoningEffort", str_val(&effort));
    }
    let stream = get(body, "stream").as_bool() == Some(true);
    value = with(&value, "stream", Value::Bool(stream));
    obj(vec![mem("ok", Value::Bool(true)), mem("value", value)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Value {
        Value::parse(s).expect("parse")
    }

    #[test]
    fn chat_to_responses_basic() {
        let body = parse(
            r#"{"model":"x","messages":[{"role":"system","content":"be terse"},{"role":"user","content":"hi"}],"max_tokens":10,"temperature":0.5}"#,
        );
        assert_eq!(
            chat_to_responses_body(&body, "m1").to_json_string(),
            r#"{"model":"m1","input":[{"role":"user","content":[{"type":"input_text","text":"hi"}]}],"instructions":"be terse","max_output_tokens":10,"temperature":0.5}"#
        );
    }

    #[test]
    fn responses_round_trip_shape() {
        let resp = parse(
            r#"{"id":"resp_1","created_at":123,"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"yo"}]}],"usage":{"input_tokens":3,"output_tokens":2}}"#,
        );
        assert_eq!(
            responses_to_chat_json(&resp, "m1").to_json_string(),
            r#"{"id":"resp_1","object":"chat.completion","created":123,"model":"m1","choices":[{"index":0,"message":{"role":"assistant","content":"yo"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}}"#
        );
    }

    #[test]
    fn parse_turns_and_sanitize() {
        let turn = parse_responses_turn(&parse(
            r#"{"model":"m","input":"hello","instructions":"sys"}"#,
        ));
        assert_eq!(
            turn.to_json_string(),
            r#"{"ok":true,"value":{"model":"m","system":"sys","messages":[{"role":"user","content":"hello"}],"stream":false}}"#
        );
        let sanitized = sanitize_chat_body(
            &parse(r#"{"preserve_thinking":true,"messages":[{"role":"developer","content":"x","thought":"t"}]}"#),
            false,
        )
        .expect("sanitize");
        assert_eq!(
            sanitized.to_json_string(),
            r#"{"messages":[{"role":"system","content":"x"}]}"#
        );
    }

    /// TR2 missing-role exact rule, recorded from real Go
    /// `ResponsesToChatRequest` @`82f140b` (18 cases, evidence
    /// local only). Go passthrough shapes (non-string role/type,
    /// non-object item: normalize fails, body unconverted) stay a
    /// local reject here — fail-open remainder, never forwarded.
    #[test]
    fn missing_role_exact_rule() {
        let reject = [
            (
                r#"{"model":"m","input":[{"type":"message","content":[{"type":"input_text","text":"hi"}]}]}"#,
                "input[0].role",
            ),
            (
                r#"{"model":"m","input":[{"type":"message","role":null,"content":"hi"}]}"#,
                "input[0].role",
            ),
            (
                r#"{"model":"m","input":[{"type":"message","role":"","content":"hi"}]}"#,
                "input[0].role",
            ),
            (
                r#"{"model":"m","input":[{"content":[{"type":"input_text","text":"hi"}]}]}"#,
                "input[0].role",
            ),
            (
                r#"{"model":"m","input":[{"type":"message","role":"user","content":"ok"},{"content":"hi"}]}"#,
                "input[1].role",
            ),
            (
                r#"{"model":"m","input":[{"type":null,"content":"hi"}]}"#,
                "input[0].role",
            ),
            (
                r#"{"model":"m","input":[{"content":null}]}"#,
                "input[0].role",
            ),
        ];
        for (body, param) in reject {
            let turn = parse_responses_turn(&parse(body));
            assert_eq!(
                turn.to_json_string(),
                format!(
                    r#"{{"ok":false,"error":"missing message role: Missing required parameter: '{param}'"}}"#
                ),
                "{body}"
            );
        }
        // Typeless item without content is skipped (Go consumeItems
        // matches no case), the valid message still converts.
        let turn = parse_responses_turn(&parse(
            r#"{"model":"m","input":[{"id":"item_1"},{"type":"message","role":"user","content":"hi"}]}"#,
        ));
        assert_eq!(
            turn.to_json_string(),
            r#"{"ok":true,"value":{"model":"m","messages":[{"role":"user","content":"hi"}],"stream":false}}"#
        );
        // Tool/reasoning items carry no role and still convert.
        for body in [
            r#"{"model":"m","input":[{"type":"function_call","call_id":"c1","name":"f","arguments":"{}"},{"type":"function_call_output","call_id":"c1","output":"x"}]}"#,
            r#"{"model":"m","input":[{"type":"reasoning","summary":[{"type":"summary_text","text":"thinking"}]},{"type":"message","role":"user","content":"hi"}]}"#,
            r#"{"model":"m","input":[{"role":"user","content":"hi"}]}"#,
        ] {
            let turn = parse_responses_turn(&parse(body));
            assert!(turn.to_json_string().starts_with(r#"{"ok":true"#), "{body}");
        }
    }

    #[test]
    fn fail_open_shape_errors_reject_locally() {
        // Go normalizeResponsesInput @82f140b: these shapes fail
        // the typed decode and Go forwards the body unconverted;
        // here they reject locally, never forwarded.
        for body in [
            r#"{"model":"m","input":42}"#,
            r#"{"model":"m","input":true}"#,
            r#"{"model":"m","input":null}"#,
            r#"{"model":"m","input":{"role":"user","content":"hi"}}"#,
            r#"{"model":"m","input":["hi"]}"#,
            r#"{"model":"m","input":[[{"role":"user"}]]}"#,
            r#"{"model":"m","input":[{"type":7,"role":"user","content":"hi"}]}"#,
            r#"{"model":"m","input":[{"role":7,"content":"hi"}]}"#,
            r#"{"model":"m","input":[{"type":"function_call","call_id":7,"name":"f","arguments":"{}"}]}"#,
            r#"{"model":"m","input":[{"type":"function_call","call_id":"c","name":7,"arguments":"{}"}]}"#,
            r#"{"model":"m","input":[{"type":"function_call","call_id":"c","name":"f","arguments":{"a":1}}]}"#,
            r#"{"model":"m","input":[{"type":"reasoning","encrypted_content":7}]}"#,
            r#"{"model":"m","input":[{"type":"reasoning","summary":"x"}]}"#,
            r#"{"model":"m","input":[{"type":"reasoning","summary":[{"text":7}]}]}"#,
            r#"{"model":"m","input":[{"type":"additional_tools","tools":{}}]}"#,
            r#"{"model":"m","input":[{"type":"additional_tools","tools":[7]}]}"#,
            // Duplicate keys: Go decode is last-wins, so the bad
            // second role is the shape error.
            r#"{"model":"m","input":[{"role":"user","role":7,"content":"hi"}]}"#,
        ] {
            let turn = parse_responses_turn(&parse(body));
            assert!(
                turn.to_json_string().starts_with(r#"{"ok":false"#),
                "{body} -> {}",
                turn.to_json_string()
            );
        }
        // Null decodes to Go's zero value: null item skipped,
        // null typed fields are absent, not errors.
        for body in [
            r#"{"model":"m","input":[null,{"role":"user","content":"hi"}]}"#,
            r#"{"model":"m","input":[{"type":null,"role":"user","content":"hi"}]}"#,
            r#"{"model":"m","input":[{"type":"reasoning","summary":[null,{"type":null,"text":null}],"encrypted_content":null},{"role":"user","content":"hi"}]}"#,
            r#"{"model":"m","input":[{"type":"additional_tools","tools":[null]}]}"#,
            r#"{"model":"m","input":"hi"}"#,
        ] {
            let turn = parse_responses_turn(&parse(body));
            assert!(
                turn.to_json_string().starts_with(r#"{"ok":true"#),
                "{body} -> {}",
                turn.to_json_string()
            );
        }
    }

    /// TR2 `CustomToolNames` threading, recorded from real Go
    /// `ResponsesToChatRequest` + stream bridge @`82f140b` (38
    /// hand + 200 generator cases, evidence local only): history
    /// marks first, then body/additional declarations; the names
    /// ride the turn as `customToolNames`, never the chat body.
    #[test]
    fn custom_tool_names_threading() {
        let names = |body: &str| {
            let turn = parse_responses_turn(&parse(body));
            turn.get("value")
                .and_then(|value| value.get("customToolNames"))
                .map(Value::to_json_string)
        };
        // Declared custom + namespace + additional_tools, deduped.
        assert_eq!(
            names(
                r#"{"model":"m","input":[{"type":"custom_tool_call","call_id":"c0","name":"hist","input":"x"},{"type":"additional_tools","tools":[{"type":"custom","name":"extra"},{"type":"custom","name":"exec"}]}],"tools":[{"type":"custom","name":"functions.exec"},{"type":"namespace","tools":[{"type":"custom","name":"nested"}]}]}"#
            )
            .as_deref(),
            Some(r#"["hist","exec","nested","extra"]"#)
        );
        // functions.-prefixed history function_call marks; plain
        // function history and chat-shaped custom do not.
        assert_eq!(
            names(
                r#"{"model":"m","input":[{"type":"function_call","call_id":"c0","name":"functions.exec","arguments":"{}"}]}"#
            )
            .as_deref(),
            Some(r#"["exec"]"#)
        );
        assert_eq!(
            names(
                r#"{"model":"m","input":[{"type":"function_call","call_id":"c0","name":"exec","arguments":"{}"}],"tools":[{"type":"custom","name":"exec","function":{"name":"exec"}}]}"#
            ),
            None
        );
        // allowed_tools filtering the declaration out cannot
        // unmark the name (Go marks before the filter).
        assert_eq!(
            names(
                r#"{"model":"m","input":"hi","tools":[{"type":"custom","name":"exec"},{"type":"function","name":"alpha","parameters":{"type":"object"}}],"tool_choice":{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"alpha"}]}}"#
            )
            .as_deref(),
            Some(r#"["exec"]"#)
        );
    }

    #[test]
    fn blank_name_history_drops_per_item_no_empty_turn() {
        // Pax acceptance / decolua #444 @44e0aa4: a blank-name
        // history call drops per item; sibling calls and turns
        // survive, and no empty tool_calls assistant turn is
        // flushed (Go/JS create the turn before the blank
        // check — that quirk is deliberately not copied).
        let body = parse(
            r#"{"model":"m","input":[{"role":"user","content":"hi"},{"type":"function_call","call_id":"c1","name":"alpha","arguments":"{}"},{"type":"function_call","call_id":"c2","name":"  ","arguments":"{}"},{"type":"function_call","call_id":"c3","name":"beta","arguments":"{}"},{"type":"function_call_output","call_id":"c1","output":"x"}]}"#,
        );
        let out = parse_responses_turn(&body).to_json_string();
        assert!(out.contains(r#""name":"alpha""#), "{out}");
        assert!(out.contains(r#""name":"beta""#), "{out}");
        assert!(!out.contains("c2"), "{out}");
        // Blank-only history: no assistant turn at all.
        let body = parse(
            r#"{"model":"m","input":[{"role":"user","content":"hi"},{"type":"function_call","call_id":"c9","name":"","arguments":"{}"}]}"#,
        );
        let out = parse_responses_turn(&body).to_json_string();
        assert!(!out.contains("toolCalls"), "{out}");
        assert!(!out.contains("c9"), "{out}");
        assert!(out.contains(r#""content":"hi""#), "{out}");
    }

    #[test]
    fn reasoning_extraction() {
        let message = parse(r#"{"reasoning":"thinking...\n\nThe answer is 42"}"#);
        assert_eq!(extract_reasoning_text(&message), "42");
        let message = parse(r#"{"reasoning":"first\n\nlast para"}"#);
        assert_eq!(extract_reasoning_text(&message), "last para");
    }
}
