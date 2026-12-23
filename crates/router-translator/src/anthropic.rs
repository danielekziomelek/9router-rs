//! Anthropic request/response translation: translator sub-unit B
//! (with [`crate::stream`]).
//!
//! Originally ported from bansos-router-go `internal/protocols`;
//! TR4/TR5 re-source behavior from
//! [9router-go](https://github.com/luqman-v1/9router-go)
//! `internal/translator` @ `82f140b` (`TranslateClaudeToOpenAI`,
//! `TranslateOpenAIToClaude`): thinking -> `reasoning_effort`,
//! billing-header strip, validation shapes, usage cache split.
//! The `{ok, value|error}` envelope shape is ours.

use crate::responses::{
    as_str, coalesce, err_result, extract_reasoning_text, get, is_arr, is_num, is_obj, items,
    js_stringify, js_template, js_trim, mem, now_milli, nullish, obj, parse_json, str_or, str_val,
    truthy, with,
};
use crate::value::Value;

/// Go `stripAnthropicBillingHeader`: leading
/// `x-anthropic-billing-header:…` line (case-insensitive)
/// removed per system block; it changes every Claude Code
/// turn and splits the cached prefix.
fn strip_billing_header(text: &str) -> &str {
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("x-anthropic-billing-header:") {
        match text.find('\n') {
            Some(i) => &text[i + 1..],
            None => "",
        }
    } else {
        text
    }
}

fn normalize_text(x: &Value) -> Option<String> {
    if nullish(x) {
        return None;
    }
    if let Some(s) = as_str(x) {
        let t = strip_billing_header(s);
        return (!js_trim(t).is_empty()).then(|| t.to_string());
    }
    if is_arr(x) {
        let mut parts: Vec<String> = Vec::new();
        for b in items(x) {
            if !is_obj(&b) {
                continue;
            }
            if let Some(t) = as_str(&get(&b, "text")) {
                let t = strip_billing_header(t);
                if !t.is_empty() {
                    parts.push(t.to_string());
                }
            }
        }
        let t = parts.join("\n");
        return (!js_trim(&t).is_empty()).then_some(t);
    }
    None
}

fn blocks_to_text(blocks: &[Value]) -> String {
    let mut texts: Vec<String> = Vec::new();
    for b in blocks {
        if is_obj(b)
            && let Some(t) = as_str(&get(b, "text"))
            && !t.is_empty()
        {
            texts.push(t.to_string());
        }
    }
    texts.join("\n\n")
}

/// Anthropic image block -> `OpenAI` `image_url` part, or `null` when
/// the block is not a usable image.
#[must_use]
pub fn image_to_open_ai(block: &Value) -> Value {
    if !is_obj(block) || str_or(&get(block, "type"), "") != "image" {
        return Value::Null;
    }
    let source = get(block, "source");
    if !is_obj(&source) {
        return Value::Null;
    }
    if str_or(&get(&source, "type"), "") == "base64"
        && truthy(&get(&source, "media_type"))
        && truthy(&get(&source, "data"))
    {
        let url = format!(
            "data:{};base64,{}",
            js_template(&get(&source, "media_type")),
            js_template(&get(&source, "data"))
        );
        return obj(vec![
            mem("type", str_val("image_url")),
            mem("image_url", obj(vec![mem("url", str_val(&url))])),
        ]);
    }
    if str_or(&get(&source, "type"), "") == "url" && truthy(&get(&source, "url")) {
        return obj(vec![
            mem("type", str_val("image_url")),
            mem("image_url", obj(vec![mem("url", get(&source, "url"))])),
        ]);
    }
    Value::Null
}

fn tool_result_content(content: &Value) -> String {
    if let Some(s) = as_str(content) {
        return s.to_string();
    }
    if is_arr(content) {
        let mut parts: Vec<String> = Vec::new();
        for b in items(content) {
            if is_obj(&b) && str_or(&get(&b, "type"), "") == "text" {
                let t = coalesce(get(&b, "text"), str_val(""));
                if truthy(&t) {
                    parts.push(js_template(&t));
                }
            }
        }
        return parts.join("\n");
    }
    String::new()
}

/// Go `emptyToolInput`: nil, empty object, or blank/`{}`/`null`
/// string carries no arguments.
fn empty_tool_input(input: &Value) -> bool {
    match input {
        Value::Null | Value::Undefined => true,
        Value::Object(members) => members.is_empty(),
        Value::String(text) => matches!(js_trim(text), "" | "{}" | "null"),
        _ => false,
    }
}

/// Go `DropArgumentlessToolCalls` @82f140b, converted lane: a
/// bare `tool_use` drops only when another call to the same
/// tool in this conversation carries arguments (a tool only
/// ever called bare survives); its paired `tool_result` /
/// `web_search_tool_result` drops with it, never orphaned.
fn drop_argumentless(messages: Vec<Value>) -> Vec<Value> {
    use std::collections::HashSet;
    let mut with_args: HashSet<String> = HashSet::new();
    for m in &messages {
        for b in items(&get(m, "content")) {
            if str_or(&get(&b, "type"), "") == "tool_use" {
                let name = str_or(&get(&b, "name"), "").to_string();
                let name = name.as_str();
                if !name.is_empty() && !empty_tool_input(&get(&b, "input")) {
                    with_args.insert(name.to_string());
                }
            }
        }
    }
    if with_args.is_empty() {
        return messages;
    }
    let mut dropped: HashSet<String> = HashSet::new();
    for m in &messages {
        for b in items(&get(m, "content")) {
            if str_or(&get(&b, "type"), "") == "tool_use"
                && with_args.contains(str_or(&get(&b, "name"), ""))
                && empty_tool_input(&get(&b, "input"))
            {
                let id = str_or(&get(&b, "id"), "").to_string();
                let id = id.as_str();
                if !id.is_empty() {
                    dropped.insert(id.to_string());
                }
            }
        }
    }
    messages
        .into_iter()
        .map(|m| {
            let content = get(&m, "content");
            if !is_arr(&content) {
                return m;
            }
            let kept: Vec<Value> = items(&content)
                .into_iter()
                .filter(|b| {
                    let ty = str_or(&get(b, "type"), "").to_string();
                    let ty = ty.as_str();
                    if ty == "tool_use"
                        && with_args.contains(str_or(&get(b, "name"), ""))
                        && empty_tool_input(&get(b, "input"))
                    {
                        return false;
                    }
                    if (ty == "tool_result" || ty == "web_search_tool_result")
                        && dropped.contains(str_or(&get(b, "tool_use_id"), ""))
                    {
                        return false;
                    }
                    true
                })
                .collect();
            with(&m, "content", Value::Array(kept))
        })
        .collect()
}

/// Go `EnsureToolCallIDs` + `fixMissingToolResponsesOpenAI`
/// @82f140b, run on the converted `OpenAI` history: an id-less
/// assistant call mints `call_<seq>_<k>` (`seq` counts assistant
/// turns carrying calls), an id-less tool result pairs with the
/// oldest pending call or mints `call_tool_<i>` (`i` = message
/// index, system turn included), and every call left without a
/// result in the contiguous tool block after its turn gets a
/// `[No response received]` result inserted at that block's end
/// — a result arriving after a non-tool turn does not count.
fn repair_tool_history(messages: Vec<Value>) -> Vec<Value> {
    use std::collections::HashSet;
    let mut messages = messages;
    let mut pending: Vec<String> = Vec::new();
    let mut tool_seq = 0_usize;
    for (i, msg) in messages.iter_mut().enumerate() {
        let role = str_or(&get(msg, "role"), "").to_string();
        let calls = items(&get(msg, "tool_calls"));
        if role == "assistant" && !calls.is_empty() {
            let mut fixed: Vec<Value> = Vec::new();
            for (k, tc) in calls.into_iter().enumerate() {
                let mut id = str_or(&get(&tc, "id"), "").to_string();
                let tc = if id.is_empty() {
                    id = format!("call_{tool_seq}_{k}");
                    with(&tc, "id", str_val(&id))
                } else {
                    tc
                };
                pending.push(id);
                fixed.push(tc);
            }
            *msg = with(msg, "tool_calls", Value::Array(fixed));
            tool_seq += 1;
        } else if role == "tool" {
            let id = str_or(&get(msg, "tool_call_id"), "").to_string();
            if id.is_empty() {
                let minted = if pending.is_empty() {
                    format!("call_tool_{i}")
                } else {
                    pending.remove(0)
                };
                *msg = with(msg, "tool_call_id", str_val(&minted));
            } else if let Some(pos) = pending.iter().position(|p| p == &id) {
                pending.remove(pos);
            }
        }
    }
    let mut result = messages;
    let mut i = 0;
    while i < result.len() {
        let calls = if str_or(&get(&result[i], "role"), "") == "assistant" {
            items(&get(&result[i], "tool_calls"))
        } else {
            Vec::new()
        };
        if !calls.is_empty() {
            let mut responded: HashSet<String> = HashSet::new();
            let mut insert = i + 1;
            for m in &result[i + 1..] {
                let tid = str_or(&get(m, "tool_call_id"), "").to_string();
                if str_or(&get(m, "role"), "") == "tool" && !tid.is_empty() {
                    responded.insert(tid);
                    insert += 1;
                } else {
                    break;
                }
            }
            let missing: Vec<Value> = calls
                .iter()
                .map(|tc| str_or(&get(tc, "id"), "").to_string())
                .filter(|id| !responded.contains(id))
                .map(|id| {
                    obj(vec![
                        mem("role", str_val("tool")),
                        mem("tool_call_id", str_val(&id)),
                        mem("content", str_val("[No response received]")),
                    ])
                })
                .collect();
            if !missing.is_empty() {
                let n = missing.len();
                let tail: Vec<Value> = result.drain(insert..).collect();
                result.extend(missing);
                result.extend(tail);
                i = insert + n - 1;
            }
        }
        i += 1;
    }
    result
}

#[allow(clippy::too_many_lines)] // one recorded conversion pass
fn convert_message(m: &Value) -> Option<Vec<Value>> {
    if !is_obj(m) {
        return None;
    }
    let role = str_or(&get(m, "role"), "\0").to_string();
    let content = get(m, "content");
    let content_text = |content: &Value| -> String {
        if let Some(s) = as_str(content) {
            return s.to_string();
        }
        if is_arr(content) {
            return blocks_to_text(&items(content));
        }
        String::new()
    };
    match role.as_str() {
        "system" | "developer" => {
            // Go: mid-conversation system becomes a user
            // `<instructions>` turn; empty drops.
            let text = content_text(&content);
            let text = js_trim(&text);
            if text.is_empty() {
                Some(Vec::new())
            } else {
                Some(vec![obj(vec![
                    mem("role", str_val("user")),
                    mem(
                        "content",
                        str_val(&format!("<instructions>\n{text}\n</instructions>")),
                    ),
                ])])
            }
        }
        "tool" => {
            // Empty id stays empty: `repair_tool_history` pairs
            // or mints it (Go `EnsureToolCallIDs`).
            let id = coalesce(
                coalesce(get(m, "tool_call_id"), get(m, "tool_use_id")),
                str_val(""),
            );
            Some(vec![obj(vec![
                mem("role", str_val("tool")),
                mem("tool_call_id", id),
                mem("content", str_val(&content_text(&content))),
            ])])
        }
        "assistant" => {
            if let Some(s) = as_str(&content) {
                return Some(vec![obj(vec![
                    mem("role", str_val("assistant")),
                    mem("content", str_val(s)),
                    mem("reasoning_content", str_val("")),
                ])]);
            }
            let blocks = if is_arr(&content) {
                items(&content)
            } else {
                Vec::new()
            };
            let text = blocks_to_text(&blocks);
            let mut reasoning_parts: Vec<String> = Vec::new();
            let mut tool_calls: Vec<Value> = Vec::new();
            for b in &blocks {
                if is_obj(b)
                    && str_or(&get(b, "type"), "") == "thinking"
                    && let Some(t) = as_str(&get(b, "thinking"))
                    && !t.is_empty()
                {
                    reasoning_parts.push(t.to_string());
                }
                if is_obj(b) && str_or(&get(b, "type"), "") == "tool_use" {
                    let input = coalesce(get(b, "input"), obj(Vec::new()));
                    tool_calls.push(obj(vec![
                        mem("id", get(b, "id")),
                        mem("type", str_val("function")),
                        mem(
                            "function",
                            obj(vec![
                                mem("name", get(b, "name")),
                                mem("arguments", str_val(&js_stringify(&input))),
                            ]),
                        ),
                    ]));
                }
            }
            let reasoning = reasoning_parts.join("\n");
            if !tool_calls.is_empty() {
                let c = if text.is_empty() {
                    Value::Null
                } else {
                    str_val(&text)
                };
                return Some(vec![obj(vec![
                    mem("role", str_val("assistant")),
                    mem("content", c),
                    mem("reasoning_content", str_val(&reasoning)),
                    mem("tool_calls", Value::Array(tool_calls)),
                ])]);
            }
            Some(vec![obj(vec![
                mem("role", str_val("assistant")),
                mem("content", str_val(&text)),
                mem("reasoning_content", str_val(&reasoning)),
            ])])
        }
        "user" => {
            let parts: Vec<Value> = if let Some(s) = as_str(&content) {
                vec![obj(vec![
                    mem("type", str_val("text")),
                    mem("text", str_val(s)),
                ])]
            } else if is_arr(&content) {
                items(&content)
            } else {
                Vec::new()
            };
            let mut tool_results: Vec<Value> = Vec::new();
            for b in &parts {
                if is_obj(b) && str_or(&get(b, "type"), "") == "tool_result" {
                    let mut out = tool_result_content(&get(b, "content"));
                    if truthy(&get(b, "is_error")) {
                        out = format!("Error: {out}");
                    }
                    tool_results.push(obj(vec![
                        mem("role", str_val("tool")),
                        mem("tool_call_id", get(b, "tool_use_id")),
                        mem("content", str_val(&out)),
                    ]));
                }
            }
            let text = blocks_to_text(&parts);
            let mut images: Vec<Value> = Vec::new();
            for b in &parts {
                let img = image_to_open_ai(b);
                if img != Value::Null {
                    images.push(img);
                }
            }
            let no_tool_results = tool_results.is_empty();
            let mut result = tool_results;
            if !text.is_empty() || !images.is_empty() {
                let mut c: Vec<Value> = Vec::new();
                if !text.is_empty() {
                    c.push(obj(vec![
                        mem("type", str_val("text")),
                        mem("text", str_val(&text)),
                    ]));
                }
                c.extend(images);
                let content_val = if c.len() == 1 && str_or(&get(&c[0], "type"), "") == "text" {
                    str_val(&text)
                } else {
                    Value::Array(c)
                };
                result.push(obj(vec![
                    mem("role", str_val("user")),
                    mem("content", content_val),
                ]));
            }
            let _ = no_tool_results;
            // Go drops empty user turns instead of forwarding
            // `user:""` (upstream 400 / cache split).
            Some(result)
        }
        _ => Some(vec![obj(vec![
            mem("role", str_val("user")),
            mem("content", str_val(&content_text(&content))),
        ])]),
    }
}

fn convert_tools(tools: &Value) -> Option<Value> {
    if !is_arr(tools) {
        return None;
    }
    let out: Vec<Value> = items(tools)
        .iter()
        .map(|t| {
            let mut function = obj(vec![
                mem("name", get(t, "name")),
                mem("description", coalesce(get(t, "description"), str_val(""))),
                mem(
                    "parameters",
                    coalesce(get(t, "input_schema"), obj(Vec::new())),
                ),
            ]);
            // Go preserves boolean `strict`, drops non-bool.
            if let Some(strict) = get(t, "strict").as_bool() {
                function = with(&function, "strict", Value::Bool(strict));
            }
            obj(vec![
                mem("type", str_val("function")),
                mem("function", function),
            ])
        })
        .collect();
    Some(Value::Array(out))
}

fn convert_tool_choice(tc: &Value) -> Option<Value> {
    // Go: string form passes through verbatim ("none" must
    // not fold to auto); unknown object type -> "auto".
    if let Some(s) = as_str(tc) {
        return Some(str_val(s));
    }
    if !is_obj(tc) {
        return None;
    }
    match str_or(&get(tc, "type"), "") {
        "any" => Some(str_val("required")),
        "none" => Some(str_val("none")),
        "tool" => Some(obj(vec![
            mem("type", str_val("function")),
            mem("function", obj(vec![mem("name", get(tc, "name"))])),
        ])),
        _ => Some(str_val("auto")),
    }
}

/// Go thinking -> `reasoning_effort` (`BudgetToLevel` midpoints).
fn reasoning_effort(body: &Value) -> Option<String> {
    let effort_of = |raw: &str| {
        let eff = raw.to_ascii_lowercase();
        if eff == "xhigh" || eff == "auto" {
            "high".to_string()
        } else {
            eff
        }
    };
    let thinking = get(body, "thinking");
    if is_obj(&thinking) {
        match str_or(&get(&thinking, "type"), "") {
            "enabled" => {
                let budget = get(&thinking, "budget_tokens").as_f64().unwrap_or(0.0);
                let level = if budget <= 0.0 {
                    "medium"
                } else if budget <= 768.0 {
                    "minimal"
                } else if budget <= 4096.0 {
                    "low"
                } else if budget <= 16384.0 {
                    "medium"
                } else if budget <= 28672.0 {
                    "high"
                } else if budget <= 80384.0 {
                    "xhigh"
                } else {
                    "max"
                };
                return Some(level.to_string());
            }
            "disabled" => return Some("none".to_string()),
            "adaptive" => {
                let eff_val = get(&get(body, "output_config"), "effort");
                let eff = str_or(&eff_val, "");
                return Some(if eff.is_empty() {
                    "high".to_string()
                } else {
                    effort_of(eff)
                });
            }
            _ => {}
        }
    }
    let eff_val = get(&get(body, "output_config"), "effort");
    let eff = str_or(&eff_val, "");
    (!eff.is_empty()).then(|| effort_of(eff))
}

/// Parse a `/v1/messages` body into the `{ok, value|error}` envelope;
/// `value` is `{model, stream, chatBody}` with the chat body lowered
/// to `OpenAI` shape.
#[must_use]
pub fn parse_anthropic_request(body: &Value) -> Value {
    if !is_obj(body) && !is_arr(body) {
        return err_result("request body must be a json object");
    }
    let model = str_or(&get(body, "model"), "").to_string();
    if model.is_empty() {
        return err_result("missing required field: model");
    }
    if !is_arr(&get(body, "messages")) {
        return err_result("missing required field: messages");
    }
    let mut out: Vec<Value> = Vec::new();
    if let Some(system) = normalize_text(&get(body, "system")) {
        out.push(obj(vec![
            mem("role", str_val("system")),
            mem("content", str_val(&system)),
        ]));
    }
    for m in drop_argumentless(items(&get(body, "messages"))) {
        let Some(conv) = convert_message(&m) else {
            return err_result("unsupported message content");
        };
        out.extend(conv);
    }
    // Go: `fixMissingToolResponsesOpenAI` on the converted
    // history, system turn included in the index.
    let out = repair_tool_history(out);
    let stream = get(body, "stream").as_bool().unwrap_or(false);
    let mut chat_body = obj(vec![
        mem("model", str_val(&model)),
        mem("messages", Value::Array(out)),
        mem("stream", Value::Bool(stream)),
    ]);
    // Go claudePositiveInt: whole number > 0 only; invalid or
    // absent max_tokens is omitted (upstream default), never
    // forwarded verbatim and never a translator 400.
    if let Some(n) = get(body, "max_tokens").as_f64()
        && n > 0.0
        && n.fract() == 0.0
        && n <= f64::from(i32::MAX)
    {
        chat_body = with(&chat_body, "max_tokens", get(body, "max_tokens"));
    }
    if let Some(effort) = reasoning_effort(body) {
        chat_body = with(&chat_body, "reasoning_effort", str_val(&effort));
    }
    if is_num(&get(body, "temperature")) {
        chat_body = with(&chat_body, "temperature", get(body, "temperature"));
    }
    if is_num(&get(body, "top_p")) {
        chat_body = with(&chat_body, "top_p", get(body, "top_p"));
    }
    // Go claudeStopSequences: string -> [string]; array ->
    // non-empty string members only.
    let ss = get(body, "stop_sequences");
    let stop: Vec<Value> = if let Some(s) = as_str(&ss) {
        if s.is_empty() {
            Vec::new()
        } else {
            vec![str_val(s)]
        }
    } else if is_arr(&ss) {
        items(&ss)
            .into_iter()
            .filter(|item| as_str(item).is_some_and(|s| !s.is_empty()))
            .collect()
    } else {
        Vec::new()
    };
    if !stop.is_empty() {
        chat_body = with(&chat_body, "stop", Value::Array(stop));
    }
    if get(&get(body, "tool_choice"), "disable_parallel_tool_use").as_bool() == Some(true) {
        chat_body = with(&chat_body, "parallel_tool_calls", Value::Bool(false));
    }
    if let Some(tools) = convert_tools(&get(body, "tools")) {
        chat_body = with(&chat_body, "tools", tools);
    }
    if let Some(tc) = convert_tool_choice(&get(body, "tool_choice")) {
        chat_body = with(&chat_body, "tool_choice", tc);
    }
    if stream {
        chat_body = with(
            &chat_body,
            "stream_options",
            obj(vec![mem("include_usage", Value::Bool(true))]),
        );
    }
    obj(vec![
        mem("ok", Value::Bool(true)),
        mem(
            "value",
            obj(vec![
                mem("model", str_val(&model)),
                mem("stream", Value::Bool(stream)),
                mem("chatBody", chat_body),
            ]),
        ),
    ])
}

/// Close truncated JSON containers (string/escape aware):
/// `{"x":1` repairs to `{"x":1}` like Go `SafeToolCallInput`.
fn repair_truncated_json(s: &str) -> String {
    let mut stack: Vec<char> = Vec::new();
    let mut in_str = false;
    let mut escaped = false;
    for c in s.chars() {
        if in_str {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' | '[' => stack.push(c),
            '}' | ']' => {
                stack.pop();
            }
            _ => {}
        }
    }
    let mut out = s.to_string();
    if in_str {
        out.push('"');
    }
    while let Some(open) = stack.pop() {
        out.push(if open == '{' { '}' } else { ']' });
    }
    out
}

/// Go usage split: cached tokens move out of `input_tokens`
/// into `cache_read_input_tokens` (Claude Code sums them;
/// leaving them in double-counts), creation preserved.
#[allow(clippy::cast_possible_truncation)] // token counts, non-negative
fn anthropic_usage(usage: &Value) -> Value {
    let num = |v: Value| v.as_f64().unwrap_or(0.0);
    let prompt = num(get(usage, "prompt_tokens"));
    let cached = num(get(&get(usage, "prompt_tokens_details"), "cached_tokens"));
    let creation = num(get(usage, "cache_creation_input_tokens"));
    let input = (prompt - cached).max(0.0);
    let mut members = vec![
        mem("input_tokens", Value::from(input as i64)),
        mem(
            "output_tokens",
            coalesce(get(usage, "completion_tokens"), Value::from(0_i64)),
        ),
    ];
    if cached > 0.0 {
        members.push(mem("cache_read_input_tokens", Value::from(cached as i64)));
    }
    if creation > 0.0 {
        members.push(mem(
            "cache_creation_input_tokens",
            Value::from(creation as i64),
        ));
    }
    obj(members)
}

/// Chat `finish_reason` -> Anthropic `stop_reason`.
#[must_use]
pub fn map_stop(reason: &str) -> &'static str {
    match reason {
        "length" => "max_tokens",
        "tool_calls" => "tool_use",
        "content_filter" => "refusal",
        _ => "end_turn",
    }
}

/// Reshape a non-streaming chat completion into an Anthropic message
/// object. The minted `msg_<millis>` id (when the completion carries
/// no id) is nondeterministic in the original; recording normalized
/// it.
#[must_use]
pub fn openai_completion_to_anthropic_message(resp: &Value, model: &str) -> Value {
    let choices = get(resp, "choices");
    let choice = if is_arr(&choices) && !items(&choices).is_empty() {
        coalesce(items(&choices)[0].clone(), obj(Vec::new()))
    } else {
        obj(Vec::new())
    };
    let message = coalesce(get(&choice, "message"), obj(Vec::new()));
    let mut content: Vec<Value> = Vec::new();
    let mut text = String::new();
    if let Some(s) = as_str(&get(&message, "content"))
        && !s.is_empty()
    {
        text = s.to_string();
    }
    if text.is_empty() && is_arr(&get(&message, "content")) {
        // Go extractContentString: text parts joined " ".
        let parts: Vec<String> = items(&get(&message, "content"))
            .iter()
            .filter_map(|b| as_str(&get(b, "text")).map(str::to_string))
            .collect();
        text = parts.join(" ");
    }
    // Go: reasoning_content becomes a thinking block whether
    // or not text is present.
    let mut reasoning = as_str(&get(&message, "reasoning_content"))
        .unwrap_or("")
        .to_string();
    if reasoning.is_empty() {
        reasoning = extract_reasoning_text(&message);
    }
    if !reasoning.is_empty() {
        content.push(obj(vec![
            mem("type", str_val("thinking")),
            mem("thinking", str_val(&reasoning)),
        ]));
    }
    if !text.is_empty() {
        content.push(obj(vec![
            mem("type", str_val("text")),
            mem("text", str_val(&text)),
        ]));
    }
    let tcs = get(&message, "tool_calls");
    if is_arr(&tcs) {
        for tc in items(&tcs) {
            if str_or(&get(&get(&tc, "function"), "name"), "").is_empty() {
                continue;
            }
            let mut input = obj(Vec::new());
            let args = coalesce(get(&get(&tc, "function"), "arguments"), str_val("{}"));
            if let Some(s) = as_str(&args) {
                if let Some(v) = parse_json(s) {
                    input = v;
                } else if let Some(v) = parse_json(&repair_truncated_json(s)) {
                    input = v;
                } else if !s.trim().is_empty() {
                    input = obj(vec![mem("raw", str_val(s))]);
                }
            } else if let Some(v) = parse_json(&js_template(&args)) {
                // JSON.parse(non-string) coerces to string first
                input = v;
            }
            content.push(obj(vec![
                mem("type", str_val("tool_use")),
                mem("id", get(&tc, "id")),
                mem("name", get(&get(&tc, "function"), "name")),
                mem("input", input),
            ]));
        }
    }
    let usage = coalesce(get(resp, "usage"), obj(Vec::new()));
    let id_val = get(resp, "id");
    let raw_id = if nullish(&id_val) {
        String::new()
    } else {
        js_template(&id_val)
    };
    let stripped = raw_id.strip_prefix("chatcmpl-").unwrap_or(&raw_id);
    let id_str = if stripped.is_empty() || stripped == "chat" {
        format!("msg_{}", now_milli())
    } else {
        stripped.to_string()
    };
    let finish = coalesce(get(&choice, "finish_reason"), str_val("stop"));
    obj(vec![
        mem("id", str_val(&id_str)),
        mem("type", str_val("message")),
        mem("role", str_val("assistant")),
        mem("model", str_val(model)),
        mem("stop_reason", str_val(map_stop(&js_template(&finish)))),
        mem("stop_sequence", Value::Null),
        mem("content", Value::Array(content)),
        mem("usage", anthropic_usage(&usage)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_render_round_trip() {
        let body = Value::parse(
            r#"{"model":"m","max_tokens":10,"system":" be terse ","messages":[{"role":"user","content":"hi"}]}"#,
        )
        .expect("parse");
        let out = parse_anthropic_request(&body).to_json_string();
        assert!(out.contains(r#""ok":true"#), "{out}");
        assert!(out.contains("be terse"), "{out}");
        let bad = parse_anthropic_request(&Value::parse("{}").expect("parse"));
        assert_eq!(
            bad.to_json_string(),
            r#"{"ok":false,"error":"missing required field: model"}"#
        );
        let resp = Value::parse(
            r#"{"id":"x","choices":[{"message":{"content":"yo"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#,
        )
        .expect("parse");
        let msg = openai_completion_to_anthropic_message(&resp, "m").to_json_string();
        assert!(msg.contains(r#""id":"x""#), "{msg}");
        assert!(msg.contains(r#""stop_reason":"end_turn""#), "{msg}");
    }

    #[test]
    fn tr4_thinking_billing_validation() {
        let body = Value::parse(
            "{\"model\":\"m\",\"max_tokens\":0,\"thinking\":{\"type\":\"enabled\",\"budget_tokens\":8192},\"system\":\"x-anthropic-billing-header: v=1\\nYou are X\",\"stop_sequences\":\"END\",\"tool_choice\":{\"type\":\"auto\",\"disable_parallel_tool_use\":true},\"messages\":[{\"role\":\"user\",\"content\":\"hi\"},{\"role\":\"user\",\"content\":\"\"}]}",
        )
        .expect("parse");
        let out = parse_anthropic_request(&body).to_json_string();
        assert!(out.contains(r#""reasoning_effort":"medium""#), "{out}");
        assert!(!out.contains("billing-header"), "{out}");
        assert!(!out.contains(r#""max_tokens""#), "{out}");
        assert!(out.contains(r#""stop":["END"]"#), "{out}");
        assert!(out.contains(r#""parallel_tool_calls":false"#), "{out}");
        assert!(!out.contains(r#""content":"""#), "{out}");
    }

    #[test]
    fn tr5_usage_reasoning_id() {
        let resp = Value::parse(
            r#"{"id":"chatcmpl-x","choices":[{"message":{"content":"hi","reasoning_content":"why"},"finish_reason":"content_filter"}],"usage":{"prompt_tokens":100,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":80},"cache_creation_input_tokens":10}}"#,
        )
        .expect("parse");
        let msg = openai_completion_to_anthropic_message(&resp, "m").to_json_string();
        assert!(msg.contains(r#""id":"x""#), "{msg}");
        assert!(msg.contains(r#""thinking":"why""#), "{msg}");
        assert!(msg.contains(r#""stop_reason":"refusal""#), "{msg}");
        assert!(msg.contains(r#""input_tokens":20"#), "{msg}");
        assert!(msg.contains(r#""cache_read_input_tokens":80"#), "{msg}");
    }
    #[test]
    fn tr4_argumentless_drop_matches_go() {
        // Go DropArgumentlessToolCalls @82f140b: bare Bash drops
        // with its result when another Bash carries arguments;
        // a tool only ever bare (TodoRead) survives.
        let body = Value::parse(
            r#"{"model":"m","max_tokens":16,"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"a b"}]},{"role":"assistant","content":[{"type":"tool_use","id":"t2","name":"Bash","input":{}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"missing required parameter"}]},{"role":"assistant","content":[{"type":"tool_use","id":"t3","name":"TodoRead","input":{}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"t3","content":"[]"}]}]}"#,
        )
        .expect("parse");
        let out = parse_anthropic_request(&body).to_json_string();
        assert!(out.contains("ls"), "{out}");
        assert!(!out.contains("missing required parameter"), "{out}");
        assert!(!out.contains("t2"), "{out}");
        assert!(out.contains("TodoRead"), "{out}");
    }

    #[test]
    fn tr4_missing_result_insert_matches_go() {
        // Recorded Go @82f140b: partial answer inserts the
        // missing result at the tool block's end, before the
        // next user turn; a late result after a user turn does
        // not prevent the insert.
        let body = Value::parse(
            r#"{"model":"m","max_tokens":16,"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}},{"type":"tool_use","id":"t2","name":"Read","input":{"path":"x"}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]},{"role":"user","content":"next"}]}"#,
        )
        .expect("parse");
        let out = parse_anthropic_request(&body).to_json_string();
        assert_eq!(out.matches("[No response received]").count(), 1, "{out}");
        let ok = out.find(r#""tool_call_id":"t1""#).expect("t1 result");
        let ins = out.find("[No response received]").expect("insert");
        let next = out.find("next").expect("next turn");
        assert!(ok < ins && ins < next, "{out}");
        let ins_id = out.find(r#""tool_call_id":"t2""#).expect("t2 insert id");
        assert!(ok < ins_id && ins_id < ins, "{out}");
        let late = Value::parse(
            r#"{"model":"m","max_tokens":16,"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]},{"role":"user","content":"wait"},{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"late"}]}]}"#,
        )
        .expect("parse");
        let out = parse_anthropic_request(&late).to_json_string();
        assert_eq!(out.matches("[No response received]").count(), 1, "{out}");
        assert!(
            out.find("[No response received]").expect("insert") < out.find("wait").expect("wait"),
            "{out}"
        );
    }

    #[test]
    fn tr4_id_minting_matches_go() {
        // Recorded Go @82f140b: id-less calls mint
        // call_<seq>_<k> per assistant turn and their missing
        // results insert under the minted ids.
        let body = Value::parse(
            r#"{"model":"m","max_tokens":16,"system":"sys","messages":[{"role":"assistant","content":[{"type":"tool_use","name":"Bash","input":{"command":"ls"}},{"type":"tool_use","id":"","name":"Read","input":{"path":"x"}}]},{"role":"assistant","content":[{"type":"tool_use","name":"Bash","input":{"command":"pwd"}}]}]}"#,
        )
        .expect("parse");
        let out = parse_anthropic_request(&body).to_json_string();
        for id in ["call_0_0", "call_0_1", "call_1_0"] {
            assert_eq!(out.matches(id).count(), 2, "{id} in {out}");
        }
        assert_eq!(out.matches("[No response received]").count(), 3, "{out}");
        // Id-less result pairs with the pending minted call;
        // no insert. Orphan id-less result mints call_tool_<i>
        // counting the system turn; named orphan stays verbatim.
        let pair = Value::parse(
            r#"{"model":"m","max_tokens":16,"messages":[{"role":"assistant","content":[{"type":"tool_use","name":"Bash","input":{"command":"ls"}}]},{"role":"user","content":[{"type":"tool_result","content":"ok"}]}]}"#,
        )
        .expect("parse");
        let out = parse_anthropic_request(&pair).to_json_string();
        assert_eq!(out.matches("call_0_0").count(), 2, "{out}");
        assert!(!out.contains("[No response received]"), "{out}");
        let orphan = Value::parse(
            r#"{"model":"m","max_tokens":16,"system":"sys","messages":[{"role":"user","content":[{"type":"tool_result","content":"ok"}]}]}"#,
        )
        .expect("parse");
        let out = parse_anthropic_request(&orphan).to_json_string();
        assert!(out.contains(r#""tool_call_id":"call_tool_1""#), "{out}");
        let ghost = Value::parse(
            r#"{"model":"m","max_tokens":16,"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"ghost","content":"ok"}]}]}"#,
        )
        .expect("parse");
        let out = parse_anthropic_request(&ghost).to_json_string();
        assert!(out.contains(r#""tool_call_id":"ghost""#), "{out}");
        assert!(!out.contains("[No response received]"), "{out}");
    }
}
