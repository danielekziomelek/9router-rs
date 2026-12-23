//! `/v1/responses` endpoint cores: the parsed-turn lowering to a
//! chat body, the upstream SSE error extractor, and the error
//! body shape.
//!
//! Ported from [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
//! `internal/server/chat.go` (`handleResponses` lowering,
//! `sseErrorMessage`) and `internal/server/server.go` (`errBody`)
//! under rust-anything (`porting/README.md`). The
//! lowering was inline in the handler; recording extracted it
//! mechanically into a function in a throwaway copy (identical
//! code, handler calls it).
//!
//! The Go originals run on decoded-JSON maps (`map[string]any`):
//! numbers are `float64`, duplicate keys are last-wins, and
//! `undefined` members of the parsed turn arrive as `nil`. The
//! functions here reproduce that conversion on the native
//! [`Value`] first, so a `parse_responses_turn` value member can
//! be passed straight in. The returned chat body is the
//! sanitized body in `jsonv.FromAny` shape (object keys sorted
//! recursively, `float64` number formatting) with
//! `stream_options` appended when streaming, matching the
//! handler's `sanitized` map plus its `jsonv` form.

use crate::responses::sanitize_chat_body;
use crate::value::{Value, format_float_g};

/// `jsonv.Value.ToAny`: decoded-JSON form. Numbers become
/// `float64` (an overflowing literal stays a literal here so its
/// infinity survives to the `maxTokens` check and `fmt` output;
/// [`from_any`] renders it as `0`, as `jsonv.FromAny` does),
/// duplicate keys last-wins, `undefined` becomes `null`.
fn go_any(value: &Value) -> Value {
    match value {
        Value::Undefined => Value::Null,
        Value::Number(literal) => match value.as_f64() {
            Some(f) if f.is_finite() => Value::float(f),
            _ => Value::Number(literal.clone()),
        },
        Value::Array(items) => Value::Array(items.iter().map(go_any).collect()),
        Value::Object(members) => {
            let mut out: Vec<(String, Value)> = Vec::with_capacity(members.len());
            for (key, member) in members {
                let member = go_any(member);
                if let Some(slot) = out.iter_mut().find(|(k, _)| k == key) {
                    slot.1 = member;
                } else {
                    out.push((key.clone(), member));
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// `jsonv.FromAny` over a decoded-JSON value: object keys sorted
/// recursively, numbers in `encoding/json` `float64` formatting
/// (non-finite becomes `0`, as `jsonv`'s `jsonFloat` does).
fn from_any(value: &Value) -> Value {
    match value {
        Value::Undefined => Value::Null,
        Value::Number(_) => match value.as_f64() {
            Some(f) if f.is_finite() => Value::float(f),
            _ => Value::Number("0".to_string()),
        },
        Value::Array(items) => Value::Array(items.iter().map(from_any).collect()),
        Value::Object(members) => {
            let mut out: Vec<(String, Value)> = members
                .iter()
                .map(|(key, member)| (key.clone(), from_any(member)))
                .collect();
            out.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn member<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key)
}

fn member_or_null(value: &Value, key: &str) -> Value {
    member(value, key).cloned().unwrap_or(Value::Null)
}

fn str_field<'a>(value: &'a Value, key: &str) -> &'a str {
    member(value, key).and_then(Value::as_str).unwrap_or("")
}

fn obj(members: Vec<(String, Value)>) -> Value {
    Value::Object(members)
}

fn mem(key: &str, value: Value) -> (String, Value) {
    (key.to_string(), value)
}

/// Lower a parsed responses turn (the `value` member of
/// `parse_responses_turn`, in decoded-JSON map semantics) to the
/// sanitized chat body the handler forwards: system message,
/// message content parts verbatim (legacy bare-`url` image
/// blocks wrap as `image_url`), `toolCallId` -> `tool_call_id`, assistant
/// `thinking` -> `reasoning_content`, `toolCalls` ->
/// `tool_calls`, tools, `maxTokens` -> `max_tokens` (nonzero
/// `float64` only), `reasoningEffort` -> `reasoning_effort`,
/// then [`sanitize_chat_body`] and `stream_options.include_usage`
/// when streaming. A non-object `parsed` lowers as the empty
/// turn, as a nil map does in the handler.
#[must_use]
#[allow(clippy::too_many_lines)] // one recorded lowering pass
pub fn responses_turn_to_chat_body(parsed: &Value, supports_developer_role: bool) -> Value {
    let parsed = go_any(parsed);
    let model = str_field(&parsed, "model").to_string();
    let stream = member(&parsed, "stream").and_then(Value::as_bool) == Some(true);

    let mut messages: Vec<Value> = Vec::new();
    let system = str_field(&parsed, "system");
    if !system.is_empty() {
        messages.push(obj(vec![
            mem("role", Value::from("system")),
            mem("content", Value::from(system)),
        ]));
    }
    if let Some(Value::Array(msgs)) = member(&parsed, "messages") {
        for m in msgs {
            if !matches!(m, Value::Object(_)) {
                continue;
            }
            let mut out = vec![mem("role", member_or_null(m, "role"))];
            let content = match member(m, "content") {
                Some(Value::String(s)) => Value::String(s.clone()),
                Some(Value::Array(parts)) => Value::Array(
                    parts
                        .iter()
                        .map(|p| {
                            // Content parts arrive chat-shaped from
                            // `parse_responses_turn` (Go
                            // `convertResponsesContent`) and survive
                            // verbatim, unknown parts included. The
                            // one legacy internal shape, an image
                            // block carrying a bare `url` member,
                            // still wraps as `image_url`.
                            let legacy_image = matches!(
                                member(p, "type").and_then(Value::as_str),
                                Some("image" | "image_url")
                            ) && member(p, "image_url").is_none()
                                && member(p, "url").is_some();
                            if legacy_image {
                                obj(vec![
                                    mem("type", Value::from("image_url")),
                                    mem(
                                        "image_url",
                                        obj(vec![mem("url", member_or_null(p, "url"))]),
                                    ),
                                ])
                            } else {
                                p.clone()
                            }
                        })
                        .collect(),
                ),
                other => other.cloned().unwrap_or(Value::Null),
            };
            out.push(mem("content", content));
            if let Some(id) = member(m, "toolCallId") {
                out.push(mem("tool_call_id", id.clone()));
            }
            if member(m, "role").and_then(Value::as_str) == Some("assistant")
                && !str_field(m, "thinking").is_empty()
            {
                out.push(mem(
                    "reasoning_content",
                    Value::from(str_field(m, "thinking")),
                ));
            }
            // Go attachReasoning: the encrypted continuity blob
            // rides on the assistant message even with no visible
            // reasoning text. The Zen transform strips it before
            // the gate wire; other lanes carry it as Go does.
            if member(m, "role").and_then(Value::as_str) == Some("assistant")
                && !str_field(m, "encryptedContent").is_empty()
            {
                out.push(mem(
                    "encrypted_content",
                    Value::from(str_field(m, "encryptedContent")),
                ));
            }
            if let Some(Value::Array(tool_calls)) = member(m, "toolCalls") {
                let calls: Vec<Value> = tool_calls
                    .iter()
                    .map(|tc| {
                        obj(vec![
                            mem("id", member_or_null(tc, "id")),
                            mem("type", Value::from("function")),
                            mem(
                                "function",
                                obj(vec![
                                    mem("name", member_or_null(tc, "name")),
                                    mem("arguments", member_or_null(tc, "arguments")),
                                ]),
                            ),
                        ])
                    })
                    .collect();
                out.push(mem("tool_calls", Value::Array(calls)));
            }
            messages.push(obj(out));
        }
    }

    let mut chat_body = vec![
        mem("model", Value::from(model)),
        mem("messages", Value::Array(messages)),
        mem("stream", Value::Bool(stream)),
    ];
    if let Some(Value::Array(tools)) = member(&parsed, "tools")
        && !tools.is_empty()
    {
        let lowered: Vec<Value> = tools
            .iter()
            .map(|t| {
                obj(vec![
                    mem("type", Value::from("function")),
                    mem("function", {
                        let mut f = vec![
                            mem("name", member_or_null(t, "name")),
                            mem("description", member_or_null(t, "description")),
                            mem("parameters", member_or_null(t, "parameters")),
                        ];
                        if let Some(strict) = member(t, "strict") {
                            f.push(mem("strict", strict.clone()));
                        }
                        obj(f)
                    }),
                ])
            })
            .collect();
        chat_body.push(mem("tools", Value::Array(lowered)));
    }
    if let Some(max_tokens) = member(&parsed, "maxTokens")
        && matches!(max_tokens, Value::Number(_))
        && max_tokens.as_f64().is_some_and(|f| f != 0.0)
    {
        chat_body.push(mem("max_tokens", max_tokens.clone()));
    }
    if let Some(tc) = member(&parsed, "toolChoice") {
        chat_body.push(mem("tool_choice", tc.clone()));
    }
    if let Some(Value::Object(extra)) = member(&parsed, "passthrough") {
        for (key, value) in extra {
            chat_body.push(mem(key, value.clone()));
        }
    }
    let reasoning_effort = str_field(&parsed, "reasoningEffort");
    if !reasoning_effort.is_empty() {
        chat_body.push(mem("reasoning_effort", Value::from(reasoning_effort)));
    }

    let chat_body = from_any(&obj(chat_body));
    // Sanitize only errors on a non-object/array body; the chat
    // body is always an object, so the fallback is unreachable.
    let sanitized = sanitize_chat_body(&chat_body, supports_developer_role).unwrap_or(chat_body);
    if stream {
        sanitized.with(
            "stream_options",
            obj(vec![mem("include_usage", Value::Bool(true))]),
        )
    } else {
        sanitized
    }
}

/// Go `fmt.Sprint` of a decoded-JSON value: strings raw, numbers
/// `%g`, `nil` as `<nil>`, slices `[a b]`, maps `map[k:v]` with
/// keys sorted.
fn go_sprint(value: &Value) -> String {
    match value {
        Value::Null | Value::Undefined => "<nil>".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::String(s) => s.clone(),
        Value::Number(_) => {
            let f = value.as_f64().unwrap_or(0.0);
            if f == 0.0 && f.is_sign_negative() {
                "-0".to_string()
            } else {
                format_float_g(f)
            }
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(go_sprint).collect();
            format!("[{}]", parts.join(" "))
        }
        Value::Object(members) => {
            let mut sorted: Vec<&(String, Value)> = members.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            let parts: Vec<String> = sorted
                .iter()
                .map(|(key, member)| format!("{key}:{}", go_sprint(member)))
                .collect();
            format!("map[{}]", parts.join(" "))
        }
    }
}

/// Extract the error message from a decoded upstream SSE frame:
/// `error.message`, else `fmt.Sprint(error)` for a non-nil
/// `error` without a string message; frames with `choices` are
/// content, not errors; `type: "error"` and
/// `type: "response.failed"` fall back to fixed strings.
#[must_use]
pub fn sse_error_message(v: &Value) -> String {
    let v = go_any(v);
    if !matches!(v, Value::Object(_)) {
        return String::new();
    }
    if let Some(error) = member(&v, "error")
        && !matches!(error, Value::Null)
    {
        if matches!(error, Value::Object(_))
            && let Some(message) = member(error, "message").and_then(Value::as_str)
        {
            return message.to_string();
        }
        return go_sprint(error);
    }
    if member(&v, "choices").is_some() {
        return String::new();
    }
    match member(&v, "type").and_then(Value::as_str) {
        Some("error") => member(&v, "message")
            .and_then(Value::as_str)
            .unwrap_or("upstream stream error")
            .to_string(),
        Some("response.failed") => member(&v, "response")
            .filter(|response| matches!(response, Value::Object(_)))
            .and_then(|response| member(response, "error"))
            .filter(|error| matches!(error, Value::Object(_)))
            .and_then(|error| member(error, "message"))
            .and_then(Value::as_str)
            .unwrap_or("upstream response failed")
            .to_string(),
        _ => String::new(),
    }
}

/// The handler's error body: `{"error":{"message":msg}}`.
#[must_use]
pub fn err_body(msg: &str) -> Value {
    obj(vec![mem(
        "error",
        obj(vec![mem("message", Value::from(msg))]),
    )])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::responses::parse_responses_turn;

    fn parse(s: &str) -> Value {
        Value::parse(s).expect("parse")
    }

    #[test]
    fn lowering_basic_and_stream_options() {
        let parsed = parse(
            r#"{"model":"m","system":"sys","messages":[{"role":"user","content":"hi"}],"stream":true}"#,
        );
        assert_eq!(
            responses_turn_to_chat_body(&parsed, false).to_json_string(),
            r#"{"messages":[{"content":"sys","role":"system"},{"content":"hi","role":"user"}],"model":"m","stream":true,"stream_options":{"include_usage":true}}"#
        );
    }

    #[test]
    fn lowering_developer_downgrade_and_parts() {
        let parsed = parse(
            r#"{"model":"m","messages":[{"role":"developer","content":"d"},{"role":"user","content":[{"type":"text","text":"a"},{"type":"image","url":"u"},5]}],"stream":false}"#,
        );
        assert_eq!(
            responses_turn_to_chat_body(&parsed, false).to_json_string(),
            r#"{"messages":[{"content":"d","role":"system"},{"content":[{"text":"a","type":"text"},{"image_url":{"url":"u"},"type":"image_url"},5],"role":"user"}],"model":"m","stream":false}"#
        );
        assert!(
            responses_turn_to_chat_body(&parsed, true)
                .to_json_string()
                .contains(r#""role":"developer""#)
        );
    }

    #[test]
    fn lowering_from_parse_responses_turn_value() {
        let turn = parse_responses_turn(&parse(
            r#"{"model":"m","input":"hello","instructions":"sys","max_output_tokens":0}"#,
        ));
        let value = turn.get("value").expect("value").clone();
        assert_eq!(
            responses_turn_to_chat_body(&value, false).to_json_string(),
            r#"{"messages":[{"content":"sys","role":"system"},{"content":"hello","role":"user"}],"model":"m","stream":false}"#
        );
    }

    #[test]
    fn custom_tool_names_never_reach_chat_body() {
        // Provider wire unchanged: customToolNames is turn-only
        // threading; the lowered chat body is byte-identical to
        // the same turn without it.
        let with = parse(
            r#"{"model":"m","messages":[{"role":"user","content":"hi"}],"tools":[{"name":"exec","description":"run (custom tool: pass input as a string)","parameters":{"type":"object","properties":{"input":{"type":"string"}}}}],"customToolNames":["exec"],"stream":true}"#,
        );
        let without = parse(
            r#"{"model":"m","messages":[{"role":"user","content":"hi"}],"tools":[{"name":"exec","description":"run (custom tool: pass input as a string)","parameters":{"type":"object","properties":{"input":{"type":"string"}}}}],"stream":true}"#,
        );
        let lowered = responses_turn_to_chat_body(&with, false).to_json_string();
        assert_eq!(
            lowered,
            responses_turn_to_chat_body(&without, false).to_json_string()
        );
        assert!(!lowered.contains("customToolNames"), "{lowered}");
        assert!(!lowered.contains("_customToolNames"), "{lowered}");
    }

    /// TR2 content-part verbatim, recorded from real Go
    /// `ResponsesToChatRequest` @`82f140b` (48 hand + 200
    /// generator cases, evidence local only): text/image parts
    /// convert, every other part and non-array content survives
    /// to the chat wire untouched.
    #[test]
    fn tr2_content_part_verbatim() {
        let lower = |body: &str| {
            let turn = parse_responses_turn(&parse(body));
            let value = turn.get("value").expect("value").clone();
            responses_turn_to_chat_body(&value, false).to_json_string()
        };
        // All-text array stays an array of chat text parts (Go),
        // extras dropped; string content is unchanged.
        assert_eq!(
            lower(
                r#"{"model":"m","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"a","extra":1},{"type":"output_text","text":"b"}]}]}"#
            ),
            r#"{"messages":[{"content":[{"text":"a","type":"text"},{"text":"b","type":"text"}],"role":"user"}],"model":"m","stream":false}"#
        );
        // input_image: file_id fallback, detail default/explicit.
        let out = lower(
            r#"{"model":"m","input":[{"type":"message","role":"user","content":[{"type":"input_image","file_id":"f1"},{"type":"input_image","image_url":"u","detail":"high"}]}]}"#,
        );
        assert!(
            out.contains(r#"{"image_url":{"detail":"auto","url":"f1"},"type":"image_url"}"#),
            "{out}"
        );
        assert!(
            out.contains(r#"{"image_url":{"detail":"high","url":"u"},"type":"image_url"}"#),
            "{out}"
        );
        // Unknown/file parts verbatim, null part as {}.
        let out = lower(
            r#"{"model":"m","input":[{"type":"message","role":"user","content":[{"type":"input_file","file_id":"f","filename":"a.pdf"},null,{"type":"refusal","refusal":"no"}]}]}"#,
        );
        assert!(
            out.contains(r#"[{"file_id":"f","filename":"a.pdf","type":"input_file"},{},{"refusal":"no","type":"refusal"}]"#),
            "{out}"
        );
        // Non-string/non-array content forwarded as-is; missing
        // content is null; an array holding a non-object part is
        // forwarded whole, unconverted.
        for (body, want) in [
            (
                r#"{"model":"m","input":[{"type":"message","role":"user","content":42}]}"#,
                r#""content":42"#,
            ),
            (
                r#"{"model":"m","input":[{"type":"message","role":"user"}]}"#,
                r#""content":null"#,
            ),
            (
                r#"{"model":"m","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"a"},5]}]}"#,
                r#""content":[{"text":"a","type":"input_text"},5]"#,
            ),
            (
                r#"{"model":"m","input":[{"type":"message","role":"user","content":[]}]}"#,
                r#""content":[]"#,
            ),
        ] {
            let out = lower(body);
            assert!(out.contains(want), "{out}");
        }
    }

    #[test]
    fn tr2_envelope_allowed_tools_blank() {
        let turn = parse_responses_turn(&parse(
            r#"{"model":"m","input":"","temperature":0.5,"tool_choice":"required","parallel_tool_calls":false,"reasoning":{"effort":"none"},"previous_response_id":"resp_1"}"#,
        ));
        let value = turn.get("value").expect("value").clone();
        let out = responses_turn_to_chat_body(&value, false).to_json_string();
        assert!(out.contains(r#""content":"...""#), "{out}");
        assert!(out.contains(r#""temperature":0.5"#), "{out}");
        assert!(out.contains(r#""tool_choice":"required""#), "{out}");
        assert!(out.contains(r#""reasoning_effort":"none""#), "{out}");
        assert!(!out.contains("previous_response_id"), "{out}");
        let bad = parse_responses_turn(&parse(
            r#"{"model":"m","input":"hi","tools":[{"type":"function","name":"a"}],"tool_choice":{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"zzz"}]}}"#,
        ));
        assert!(
            bad.to_json_string()
                .contains("allowed_tools matched no declared tool"),
            "{bad:?}"
        );
    }

    #[test]
    fn tr2_additional_tools_and_encrypted_content() {
        let lower = |body: &str| {
            let turn = parse_responses_turn(&parse(body));
            let value = turn.get("value").expect("value").clone();
            responses_turn_to_chat_body(&value, false).to_json_string()
        };
        // Body tools first, then additional_tools (Go applyTools).
        let out = lower(
            r#"{"model":"m","tools":[{"type":"function","name":"from_body","parameters":{"type":"object"}}],"input":[{"type":"additional_tools","tools":[{"type":"function","name":"from_input","parameters":{"type":"object"}}]},{"type":"message","role":"user","content":"hi"}]}"#,
        );
        assert!(
            out.find("from_body").unwrap() < out.find("from_input").unwrap(),
            "{out}"
        );
        // Additional-only tools survive; allowed_tools can pin them.
        let out = lower(
            r#"{"model":"m","tool_choice":{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"only_input"}]},"input":[{"type":"additional_tools","tools":[{"type":"function","name":"only_input","parameters":{"type":"object"}}]},{"type":"message","role":"user","content":"hi"}]}"#,
        );
        assert!(out.contains("only_input"), "{out}");
        // Encrypted blob attaches to the following assistant call,
        // with the summary as reasoning_content.
        let out = lower(
            r#"{"model":"m","input":[{"type":"reasoning","summary":[{"type":"summary_text","text":"thinking hard"}],"encrypted_content":"blob"},{"type":"function_call","call_id":"c1","name":"alpha","arguments":"{}"}]}"#,
        );
        assert!(out.contains(r#""encrypted_content":"blob""#), "{out}");
        assert!(
            out.contains(r#""reasoning_content":"thinking hard""#),
            "{out}"
        );
        // Blob alone is not visible text.
        let out = lower(
            r#"{"model":"m","input":[{"type":"reasoning","encrypted_content":"blob"},{"type":"message","role":"assistant","content":"answer"}]}"#,
        );
        assert!(out.contains(r#""encrypted_content":"blob""#), "{out}");
        assert!(!out.contains("reasoning_content"), "{out}");
        // A user turn in between discards the buffer (Go
        // discardReasoning); it must not resurface later.
        let out = lower(
            r#"{"model":"m","input":[{"type":"reasoning","summary":[{"type":"summary_text","text":"t"}],"encrypted_content":"blob"},{"type":"message","role":"user","content":"next"},{"type":"message","role":"assistant","content":"answer"}]}"#,
        );
        assert!(!out.contains("blob"), "{out}");
        assert!(!out.contains("reasoning_content"), "{out}");
    }

    #[test]
    fn sse_error_shapes() {
        assert_eq!(
            sse_error_message(&parse(r#"{"error":{"message":"boom"}}"#)),
            "boom"
        );
        assert_eq!(
            sse_error_message(&parse(r#"{"error":{"z":1,"a":[1,2.5,true,null,"x y"]}}"#)),
            "map[a:[1 2.5 true <nil> x y] z:1]"
        );
        assert_eq!(sse_error_message(&parse(r#"{"choices":[]}"#)), "");
        assert_eq!(
            sse_error_message(&parse(r#"{"type":"response.failed"}"#)),
            "upstream response failed"
        );
        assert_eq!(sse_error_message(&Value::Null), "");
    }

    #[test]
    fn err_body_shape() {
        assert_eq!(
            err_body("boom").to_json_string(),
            r#"{"error":{"message":"boom"}}"#
        );
    }
}
