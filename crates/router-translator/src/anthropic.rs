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

use crate::dsml::extract_dsml_tool_calls;
use crate::responses::{
    as_str, coalesce, err_result, extract_reasoning_text, get, is_arr, is_num, is_obj, items,
    js_stringify, js_template, js_trim, mem, now_milli, nullish, obj, parse_json, str_or, str_val,
    truthy, with,
};
use crate::sanitize::{normalize_go_map, repair_truncated_json, sanitize_tool_args};
use router_core::pricing::{PricingSeed, TokenCounts};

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
    texts.join("\n")
}

/// `OpenAI` text part; Go `omitempty` drops an empty `text`.
fn text_part(text: &str) -> Value {
    if text.is_empty() {
        obj(vec![mem("type", str_val("text"))])
    } else {
        obj(vec![
            mem("type", str_val("text")),
            mem("text", str_val(text)),
        ])
    }
}

/// Anthropic image block -> `OpenAI` `image_url` part, or `null` when
/// the block is not a usable image. Base64 sources emit even with an
/// empty media type/data (Go `request_message.go` / JS
/// `claude-to-openai.js:197`); a `url` source is retained as a
/// deliberate improvement over Go/JS, which drop it.
#[must_use]
pub fn image_to_open_ai(block: &Value) -> Value {
    if !is_obj(block) || str_or(&get(block, "type"), "") != "image" {
        return Value::Null;
    }
    let source = get(block, "source");
    if !is_obj(&source) {
        return Value::Null;
    }
    if str_or(&get(&source, "type"), "") == "base64" {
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

/// Anthropic document block -> `OpenAI` `file` part (Go
/// `request_message.go:95`): base64 source only, `file_data` data
/// URI; url/text sources drop, as in Go (JS has no document case).
fn document_to_open_ai(block: &Value) -> Value {
    if !is_obj(block) || str_or(&get(block, "type"), "") != "document" {
        return Value::Null;
    }
    let source = get(block, "source");
    if !is_obj(&source) || str_or(&get(&source, "type"), "") != "base64" {
        return Value::Null;
    }
    let url = format!(
        "data:{};base64,{}",
        js_template(&get(&source, "media_type")),
        js_template(&get(&source, "data"))
    );
    obj(vec![
        mem("type", str_val("file")),
        mem("file", obj(vec![mem("file_data", str_val(&url))])),
    ])
}

/// Tool-result content split Go-style: text parts joined `\n`
/// (empty text parts kept), base64 images lifted out for the
/// following user turn (media type defaults `image/png`), and a
/// non-string/non-array content stringified raw.
fn tool_result_content(content: &Value) -> (String, Vec<Value>) {
    if let Some(s) = as_str(content) {
        return (s.to_string(), Vec::new());
    }
    if is_arr(content) {
        let mut parts: Vec<String> = Vec::new();
        let mut images: Vec<Value> = Vec::new();
        for b in items(content) {
            if !is_obj(&b) {
                continue;
            }
            match str_or(&get(&b, "type"), "") {
                "text" => parts.push(str_or(&get(&b, "text"), "").to_string()),
                "image" => {
                    let source = get(&b, "source");
                    if is_obj(&source) && str_or(&get(&source, "type"), "") == "base64" {
                        let media_owned = str_or(&get(&source, "media_type"), "").to_string();
                        let media = if media_owned.is_empty() {
                            "image/png"
                        } else {
                            &media_owned
                        };
                        let url =
                            format!("data:{media};base64,{}", js_template(&get(&source, "data")));
                        images.push(obj(vec![
                            mem("type", str_val("image_url")),
                            mem("image_url", obj(vec![mem("url", str_val(&url))])),
                        ]));
                    }
                }
                _ => {}
            }
        }
        return (parts.join("\n"), images);
    }
    if nullish(content) {
        return (String::new(), Vec::new());
    }
    (js_stringify(content), Vec::new())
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
                mem(
                    "content",
                    if content_text(&content).is_empty() {
                        Value::Null
                    } else {
                        str_val(&content_text(&content))
                    },
                ),
            ])])
        }
        "assistant" => {
            if let Some(s) = as_str(&content) {
                return Some(vec![obj(vec![
                    mem("role", str_val("assistant")),
                    mem("content", str_val(s)),
                ])]);
            }
            let blocks = if is_arr(&content) {
                items(&content)
            } else {
                Vec::new()
            };
            let mut parts: Vec<Value> = Vec::new();
            let mut reasoning_parts: Vec<String> = Vec::new();
            let mut tool_calls: Vec<Value> = Vec::new();
            for b in &blocks {
                if !is_obj(b) {
                    continue;
                }
                match str_or(&get(b, "type"), "") {
                    "text" => parts.push(text_part(str_or(&get(b, "text"), ""))),
                    "image" => {
                        let img = image_to_open_ai(b);
                        if img != Value::Null {
                            parts.push(img);
                        }
                    }
                    "document" => {
                        let doc = document_to_open_ai(b);
                        if doc != Value::Null {
                            parts.push(doc);
                        }
                    }
                    "thinking" => {
                        if let Some(t) = as_str(&get(b, "thinking"))
                            && !t.is_empty()
                        {
                            reasoning_parts.push(t.to_string());
                        }
                    }
                    "tool_use" => {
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
                    _ => {}
                }
            }
            let reasoning = reasoning_parts.join("\n");
            let text_only = parts.iter().all(|p| str_or(&get(p, "type"), "") == "text");
            let joined = parts
                .iter()
                .filter(|p| str_or(&get(p, "type"), "") == "text")
                .map(|p| str_or(&get(p, "text"), "").to_string())
                .collect::<Vec<_>>()
                .join("\n");
            if !tool_calls.is_empty() {
                let c = if joined.is_empty() {
                    Value::Null
                } else {
                    str_val(&joined)
                };
                let mut msg = obj(vec![mem("role", str_val("assistant")), mem("content", c)]);
                if !reasoning.is_empty() {
                    msg = with(&msg, "reasoning_content", str_val(&reasoning));
                }
                msg = with(&msg, "tool_calls", Value::Array(tool_calls));
                return Some(vec![msg]);
            }
            // Go drops assistant turns whose blocks convert to
            // nothing (e.g. a lone url document).
            if parts.is_empty() && reasoning.is_empty() {
                return Some(Vec::new());
            }
            let content = if text_only {
                if joined.is_empty() {
                    Value::Null
                } else {
                    str_val(&joined)
                }
            } else {
                Value::Array(parts)
            };
            let mut msg = obj(vec![
                mem("role", str_val("assistant")),
                mem("content", content),
            ]);
            if !reasoning.is_empty() {
                msg = with(&msg, "reasoning_content", str_val(&reasoning));
            }
            Some(vec![msg])
        }
        "user" => {
            // Go `convertClaudeMessage`: parts keep document
            // order; text-only collapses to a `\n`-joined string,
            // any media part keeps the array. Tool-result images
            // lift into the following user turn behind a
            // `[Image from tool result <id>]` marker (JS
            // `claude-to-openai.js:241` same).
            let blocks: Vec<Value> = if let Some(s) = as_str(&content) {
                vec![obj(vec![
                    mem("type", str_val("text")),
                    mem("text", str_val(s)),
                ])]
            } else if is_arr(&content) {
                items(&content)
            } else if is_obj(&content) {
                vec![content.clone()]
            } else {
                Vec::new()
            };
            let mut parts: Vec<Value> = Vec::new();
            let mut tool_results: Vec<Value> = Vec::new();
            for b in &blocks {
                if !is_obj(b) {
                    continue;
                }
                match str_or(&get(b, "type"), "") {
                    "text" => parts.push(text_part(str_or(&get(b, "text"), ""))),
                    "image" => {
                        let img = image_to_open_ai(b);
                        if img != Value::Null {
                            parts.push(img);
                        }
                    }
                    "document" => {
                        let doc = document_to_open_ai(b);
                        if doc != Value::Null {
                            parts.push(doc);
                        }
                    }
                    "tool_result" => {
                        let (out, images) = tool_result_content(&get(b, "content"));
                        tool_results.push(obj(vec![
                            mem("role", str_val("tool")),
                            mem("tool_call_id", get(b, "tool_use_id")),
                            mem(
                                "content",
                                if out.is_empty() {
                                    Value::Null
                                } else {
                                    str_val(&out)
                                },
                            ),
                        ]));
                        if !images.is_empty() {
                            parts.push(obj(vec![
                                mem("type", str_val("text")),
                                mem(
                                    "text",
                                    str_val(&format!(
                                        "[Image from tool result {}]",
                                        js_template(&get(b, "tool_use_id"))
                                    )),
                                ),
                            ]));
                            parts.extend(images);
                        }
                    }
                    _ => {}
                }
            }
            let collapse = |parts: Vec<Value>| -> Value {
                if parts.iter().all(|p| str_or(&get(p, "type"), "") == "text") {
                    let texts: Vec<String> = parts
                        .iter()
                        .map(|p| str_or(&get(p, "text"), "").to_string())
                        .collect();
                    str_val(&texts.join("\n"))
                } else {
                    Value::Array(parts)
                }
            };
            if !tool_results.is_empty() {
                let mut result = tool_results;
                if !parts.is_empty() {
                    result.push(obj(vec![
                        mem("role", str_val("user")),
                        mem("content", collapse(parts)),
                    ]));
                }
                return Some(result);
            }
            if parts.is_empty() {
                return Some(Vec::new());
            }
            let collapsed = collapse(parts);
            // Go drops empty user turns instead of forwarding
            // `user:""` (upstream 400 / cache split).
            if as_str(&collapsed).is_some_and(|s| js_trim(s).is_empty()) {
                return Some(Vec::new());
            }
            Some(vec![obj(vec![
                mem("role", str_val("user")),
                mem("content", collapsed),
            ])])
        }
        _ => Some(vec![obj(vec![
            mem("role", str_val("user")),
            mem(
                "content",
                if content_text(&content).is_empty() {
                    Value::Null
                } else {
                    str_val(&content_text(&content))
                },
            ),
        ])]),
    }
}

/// Go `applyInlineToolEdits` (`request_toolcalls.go:168`):
/// replay mid-conversation `tool_addition` / `tool_removal`
/// blocks into the outgoing tool list, then remove those
/// blocks (and turns left empty). Addition replaces a same-name
/// tool in place, appends in first-addition order (last
/// definition wins); removal deletes by name — including the
/// Go quirk that a removal does not cancel a pending addition
/// of a not-yet-listed tool. JS has no inline-tools handling
/// (blocks ignored, tool never reaches `tools`); Go wins.
/// Returns `(messages, tools)`; tools is `None` when the
/// outgoing list is empty after edits.
fn apply_inline_tool_edits(messages: Vec<Value>, tools: &Value) -> (Vec<Value>, Option<Value>) {
    use std::collections::{HashMap, HashSet};
    let mut added: HashMap<String, Value> = HashMap::new();
    let mut added_order: Vec<String> = Vec::new();
    let mut removed: HashSet<String> = HashSet::new();
    let mut changed = false;
    let mut kept: Vec<Value> = Vec::new();
    for m in &messages {
        let m = m.clone();
        let content = get(&m, "content");
        if !is_obj(&m) || !is_arr(&content) {
            kept.push(m);
            continue;
        }
        let mut kept_blocks: Vec<Value> = Vec::new();
        for b in items(&content) {
            if !is_obj(&b) {
                kept_blocks.push(b);
                continue;
            }
            match str_or(&get(&b, "type"), "") {
                "tool_addition" => {
                    changed = true;
                    let def = get(&b, "tool");
                    let name = str_or(&get(&def, "name"), "").to_string();
                    if name.is_empty() {
                        continue;
                    }
                    let mut tool = obj(vec![mem("name", str_val(&name))]);
                    let desc = str_or(&get(&def, "description"), "").to_string();
                    if !desc.is_empty() {
                        tool = with(&tool, "description", str_val(&desc));
                    }
                    let params = get(&def, "input_schema");
                    let params = if nullish(&params) {
                        obj(vec![
                            mem("type", str_val("object")),
                            mem("properties", obj(Vec::new())),
                        ])
                    } else {
                        params
                    };
                    tool = with(&tool, "input_schema", params);
                    if !added.contains_key(&name) {
                        added_order.push(name.clone());
                    }
                    added.insert(name, tool);
                }
                "tool_removal" => {
                    changed = true;
                    let name = str_or(&get(&b, "name"), "").to_string();
                    if !name.is_empty() {
                        removed.insert(name);
                    }
                }
                _ => kept_blocks.push(b),
            }
        }
        if kept_blocks.is_empty() {
            continue;
        }
        kept.push(with(&m, "content", Value::Array(kept_blocks)));
    }
    if !changed {
        // Go returns the body untouched.
        let tools = if is_arr(tools) {
            Some(tools.clone())
        } else {
            None
        };
        return (messages, tools);
    }
    let mut out: Vec<Value> = Vec::new();
    if is_arr(tools) {
        for t in items(tools) {
            if !is_obj(&t) {
                out.push(t);
                continue;
            }
            let name = str_or(&get(&t, "name"), "").to_string();
            if removed.contains(&name) {
                continue;
            }
            if let Some(repl) = added.remove(&name) {
                out.push(repl);
                continue;
            }
            out.push(t);
        }
    }
    for name in &added_order {
        if let Some(repl) = added.remove(name) {
            out.push(repl);
        }
    }
    let tools = if out.is_empty() {
        None
    } else {
        Some(Value::Array(out))
    };
    (kept, tools)
}

fn convert_tools(tools: &Value) -> Option<Value> {
    if !is_arr(tools) || items(tools).is_empty() {
        return None;
    }
    let out: Vec<Value> = items(tools)
        .iter()
        .map(|t| {
            let mut function = obj(vec![mem("name", get(t, "name"))]);
            // Go omits empty description (`omitempty`).
            let desc = get(t, "description");
            if as_str(&desc).is_some_and(|d| !d.is_empty()) {
                function = with(&function, "description", desc);
            }
            function = with(
                &function,
                "parameters",
                coalesce(get(t, "input_schema"), obj(Vec::new())),
            );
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
    if !matches!(tc, Value::Object(_)) {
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
    // Go order: argumentless drop, then inline tool edits.
    let (messages, edited_tools) = apply_inline_tool_edits(
        drop_argumentless(items(&get(body, "messages"))),
        &get(body, "tools"),
    );
    for m in &messages {
        let Some(conv) = convert_message(m) else {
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
    if let Some(tools) = edited_tools.as_ref().and_then(convert_tools) {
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

/// Go `GetCachedTokens`: flat `cached_tokens` wins when
/// positive, else nested `prompt_tokens_details.cached_tokens`
/// when positive, else zero.
fn cached_tokens(usage: &Value) -> i64 {
    let int = |v: Value| crate::responses::go_int64(v.as_f64().unwrap_or(0.0));
    let flat = int(get(usage, "cached_tokens"));
    if flat > 0 {
        return flat;
    }
    let nested = int(get(&get(usage, "prompt_tokens_details"), "cached_tokens"));
    if nested > 0 { nested } else { 0 }
}

/// Pricing token counts from a chat usage object (Go
/// `OpenAIUsage.PricingTokens`): prompt/completion, cached via
/// [`cached_tokens`], flat cache-creation and its 1-hour share,
/// reasoning from `completion_tokens_details` only.
fn pricing_tokens(usage: &Value) -> TokenCounts {
    let int = |v: Value| crate::responses::go_int64(v.as_f64().unwrap_or(0.0));
    TokenCounts {
        prompt_tokens: int(get(usage, "prompt_tokens")),
        completion_tokens: int(get(usage, "completion_tokens")),
        cached_tokens: cached_tokens(usage),
        cache_creation_tokens: int(get(usage, "cache_creation_input_tokens")),
        cache_creation_1h_tokens: int(get(usage, "cache_creation_1h_input_tokens")),
        reasoning_tokens: int(get(
            &get(usage, "completion_tokens_details"),
            "reasoning_tokens",
        )),
    }
}

/// Go `StampCost` wire members: `cost` plus `cost_details`
/// with each zero side omitted (`omitempty`). Empty when the
/// seed is unset, nothing prices the model, or the total is
/// exactly zero — an invented zero is worse than an absent
/// field. Shared by the non-stream message and the stream
/// terminal so both read one calculation.
pub(crate) fn cost_members(seed: &PricingSeed, tokens: TokenCounts) -> Vec<(String, Value)> {
    let Some((breakdown, total)) = seed.estimate(tokens) else {
        return Vec::new();
    };
    if total == 0.0 || !total.is_finite() {
        return Vec::new();
    }
    let mut details = Vec::new();
    if breakdown.prompt_cost != 0.0 {
        details.push(mem(
            "upstream_inference_prompt_cost",
            Value::float(breakdown.prompt_cost),
        ));
    }
    if breakdown.completion_cost != 0.0 {
        details.push(mem(
            "upstream_inference_completions_cost",
            Value::float(breakdown.completion_cost),
        ));
    }
    vec![
        mem("cost", Value::float(total)),
        mem("cost_details", obj(details)),
    ]
}

/// Go usage split: cached tokens move out of `input_tokens`
/// into `cache_read_input_tokens` (Claude Code sums them;
/// leaving them in double-counts), creation preserved, then
/// the priced cost stamp when the seed prices the turn.
fn anthropic_usage(usage: &Value, seed: &PricingSeed) -> Value {
    let tokens = pricing_tokens(usage);
    let input = (tokens.prompt_tokens - tokens.cached_tokens).max(0);
    let mut members = vec![
        mem("input_tokens", Value::from(input)),
        mem(
            "output_tokens",
            coalesce(get(usage, "completion_tokens"), Value::from(0_i64)),
        ),
    ];
    if tokens.cached_tokens > 0 {
        members.push(mem(
            "cache_read_input_tokens",
            Value::from(tokens.cached_tokens),
        ));
    }
    if tokens.cache_creation_tokens > 0 {
        members.push(mem(
            "cache_creation_input_tokens",
            Value::from(tokens.cache_creation_tokens),
        ));
    }
    members.extend(cost_members(seed, tokens));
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
pub fn openai_completion_to_anthropic_message(resp: &Value, _model: &str) -> Value {
    openai_completion_to_anthropic_message_priced(resp, &PricingSeed::default())
}

/// [`openai_completion_to_anthropic_message`] with the serving
/// provider/model pricing seed (Go `TranslateOpenAIToClaude`
/// seed): the usage block stamps the same cost the activity
/// ledger records. The echoed model still comes from the
/// upstream response, never the seed.
#[must_use]
#[allow(clippy::too_many_lines)] // one recorded conversion pass
pub fn openai_completion_to_anthropic_message_priced(resp: &Value, seed: &PricingSeed) -> Value {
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
    // Go DSML: strip inline DSML markup from prose, promote
    // invokes to tool_use blocks after structured tool_calls.
    let (cleaned_text, dsml_calls) = if text.is_empty() {
        (text, Vec::new())
    } else {
        extract_dsml_tool_calls(&text)
    };
    let text = cleaned_text;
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
            let raw_args = coalesce(get(&get(&tc, "function"), "arguments"), str_val("{}"));
            // Go `sanitizeToolArgs` before `SafeToolCallInput`.
            let args = match as_str(&raw_args) {
                Some(s) => str_val(&sanitize_tool_args(
                    str_or(&get(&get(&tc, "function"), "name"), ""),
                    s,
                )),
                None => raw_args,
            };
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
            // Go strips the `proxy_` prefix from the emitted
            // name and re-marshals input as a Go map (sorted
            // keys, float64 numbers).
            let raw_name = str_or(&get(&get(&tc, "function"), "name"), "").to_string();
            let name = raw_name.strip_prefix("proxy_").unwrap_or(&raw_name);
            content.push(obj(vec![
                mem("type", str_val("tool_use")),
                mem("id", get(&tc, "id")),
                mem("name", str_val(name)),
                mem("input", normalize_go_map(&input)),
            ]));
        }
    }
    for call in &dsml_calls {
        // Go: SafeToolCallInput(arguments), id "" (no minting),
        // name as-is (no sanitizeToolArgs / proxy_ strip).
        let mut input = obj(Vec::new());
        if let Some(v) = parse_json(&call.arguments) {
            input = v;
        } else if let Some(v) = parse_json(&repair_truncated_json(&call.arguments)) {
            input = v;
        } else if !call.arguments.trim().is_empty() {
            input = obj(vec![mem("raw", str_val(&call.arguments))]);
        }
        content.push(obj(vec![
            mem("type", str_val("tool_use")),
            mem("id", str_val("")),
            mem("name", str_val(&call.name)),
            mem("input", normalize_go_map(&input)),
        ]));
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
    // Model echo (Go `modelName`): upstream resp.model wins;
    // empty falls back to claude-3-5-sonnet (JS MODEL_FALLBACK
    // is "unknown" — Go wins). The caller-resolved id is not
    // echoed over the upstream's own name.
    let resp_model_val = get(resp, "model");
    let resp_model = str_or(&resp_model_val, "");
    let model = if resp_model.is_empty() {
        "claude-3-5-sonnet"
    } else {
        resp_model
    };
    obj(vec![
        mem("id", str_val(&id_str)),
        mem("type", str_val("message")),
        mem("role", str_val("assistant")),
        mem("model", str_val(model)),
        mem("stop_reason", str_val(map_stop(&js_template(&finish)))),
        mem("stop_sequence", Value::Null),
        mem("content", Value::Array(content)),
        mem("usage", anthropic_usage(&usage, seed)),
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
    #[test]
    fn tr4_media_inline_sanitize_match_go() {
        // Document base64 -> file part; tool-result image lifts
        // behind its marker; order preserved.
        let body = Value::parse(
            r#"{"model":"m","max_tokens":16,"messages":[{"role":"user","content":[{"type":"text","text":"see"},{"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"QUJD"}},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"aGk="}}]},{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"shot"},{"type":"image","source":{"type":"base64","data":"aGk="}}]}]}]}"#,
        )
        .expect("parse");
        let out = parse_anthropic_request(&body).to_json_string();
        assert!(
            out.contains(
                r#""type":"file","file":{"file_data":"data:application/pdf;base64,QUJD"}"#
            ),
            "{out}"
        );
        assert!(out.contains("[Image from tool result t1]"), "{out}");
        assert!(out.contains("data:image/png;base64,aGk="), "{out}");
        assert!(
            out.find("see").expect("text") < out.find("application/pdf").expect("doc"),
            "{out}"
        );
        // Inline addition replaces + appends, removal deletes,
        // edit-only turn drops.
        let body = Value::parse(
            r#"{"model":"m","max_tokens":16,"tools":[{"name":"Bash","description":"old","input_schema":{"type":"object"}},{"name":"Read","input_schema":{"type":"object"}}],"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":[{"type":"tool_addition","tool":{"type":"tool_definition","name":"Bash","description":"new","input_schema":{"type":"object","properties":{"command":{"type":"string"}}}}},{"type":"tool_addition","tool":{"name":"Grep"}},{"type":"tool_removal","name":"Read"}]}]}"#,
        )
        .expect("parse");
        let out = parse_anthropic_request(&body).to_json_string();
        assert!(
            out.contains(r#""name":"Bash","description":"new""#),
            "{out}"
        );
        assert!(out.contains(r#""name":"Grep""#), "{out}");
        assert!(!out.contains(r#""name":"Read""#), "{out}");
        assert!(!out.contains("tool_addition"), "{out}");
        // sanitizeToolArgs: Read clamp/pages, search fallback,
        // non-branch bytes untouched.
        let resp = Value::parse(
            r#"{"id":"x","choices":[{"message":{"tool_calls":[{"id":"c1","type":"function","function":{"name":"Read","arguments":"{\"limit\":\"5000\",\"offset\":\"-3\",\"file_path\":\"a.txt\",\"pages\":\"1-5\",\"thought\":\"x\"}"}},{"id":"c2","type":"function","function":{"name":"web_search","arguments":"{}"}},{"id":"c3","type":"function","function":{"name":"alpha","arguments":"{\"n\":9007199254740993}"}}]},"finish_reason":"tool_calls"}],"usage":{}}"#,
        )
        .expect("parse");
        let msg = openai_completion_to_anthropic_message(&resp, "m").to_json_string();
        assert!(msg.contains(r#""limit":2000"#), "{msg}");
        assert!(msg.contains(r#""offset":0"#), "{msg}");
        assert!(!msg.contains("pages"), "{msg}");
        assert!(msg.contains(r#""query":"search""#), "{msg}");
        assert!(msg.contains("9007199254740992"), "{msg}"); // Go map float64
        // Url image source retained (deliberate improvement
        // over Go/JS drop, excluded from recorded corpus).
        let body = Value::parse(
            r#"{"model":"m","max_tokens":16,"messages":[{"role":"user","content":[{"type":"image","source":{"type":"url","url":"https://example.com/a.png"}}]}]}"#,
        )
        .expect("parse");
        let out = parse_anthropic_request(&body).to_json_string();
        assert!(out.contains("https://example.com/a.png"), "{out}");
    }

    #[test]
    fn priced_usage_stamp_and_omission() {
        let resp = Value::parse(
            r#"{"id":"x","model":"claude-sonnet-4.5","choices":[{"message":{"content":"yo"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1000000,"completion_tokens":100000,"cached_tokens":400000,"prompt_tokens_details":{"cached_tokens":1},"cache_creation_input_tokens":100000,"cache_creation_1h_input_tokens":25000,"completion_tokens_details":{"reasoning_tokens":10000}}}"#,
        )
        .expect("parse");
        let seed = PricingSeed::new(
            "zen",
            "claude-sonnet-4.5",
            router_core::pricing::UserPricing::empty(),
            router_core::pricing::SyncedPricing::empty_arc(),
        );
        let msg = openai_completion_to_anthropic_message_priced(&resp, &seed).to_json_string();
        // Flat cached wins over nested; input splits cached out.
        assert!(msg.contains(r#""input_tokens":600000"#), "{msg}");
        assert!(msg.contains(r#""cache_read_input_tokens":400000"#), "{msg}");
        assert!(msg.contains(r#""cost":"#), "{msg}");
        assert!(
            msg.contains(r#""upstream_inference_prompt_cost":"#),
            "{msg}"
        );
        assert!(
            msg.contains(r#""upstream_inference_completions_cost":"#),
            "{msg}"
        );
        // Free and unpriced omit cost exactly.
        for model in ["big-pickle", "no-such-model-xyz"] {
            let seed = PricingSeed::new(
                "zen",
                model,
                router_core::pricing::UserPricing::empty(),
                router_core::pricing::SyncedPricing::empty_arc(),
            );
            let msg = openai_completion_to_anthropic_message_priced(&resp, &seed).to_json_string();
            assert!(!msg.contains(r#""cost":"#), "{model}: {msg}");
        }
    }
}
