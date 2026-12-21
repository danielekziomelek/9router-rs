//! Ordered JSON marshal: the Zen gate request-body shaping.
//!
//! Ported from bansos-router-go `internal/server/ordered.go` under
//! rust-anything: 851/851 recorded cases exact, gate passed, fuzz
//! 820/820 + 815/815 (valid-body generator) and 1256/1256 (built-in)
//! (`porting/units/ordered`). The originals are unexported and take
//! `any`/`map[string]any`, so recording went through exported wrappers
//! in a throwaway copy of bansos-router-go; the real repo was not
//! modified.
//!
//! Why a native [`Value`] instead of `serde_json::Value`: number
//! literals must survive byte-exact (Go `json.Number` parity — `1e2`,
//! `1E+2` and `0.10` stay as written). `serde_json` normalizes exponent
//! literals even with `arbitrary_precision` (`1e2` prints as `1e+2`),
//! which the recording proves the original does not do. Object members
//! keep insertion order; duplicate keys marshal last-wins, matching the
//! Go map the original writes from.
//!
//! Named gaps versus the Go original, all recorded in the unit README:
//! typed fallback values (`[]string`, `map[string]string`) marshal in Go
//! through `encoding/json` with HTML escaping — this `Value` model has
//! one array/object type and always writes the unescaped form, which is
//! the `map[string]any` path production bodies take. A nil slice/map
//! (`null` in Go) has no distinct representation here.

use std::cmp::Ordering;

use crate::json_string::append_json_string;

/// A JSON value with byte-exact number literals and insertion-ordered
/// object members.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    /// A JSON number literal, emitted verbatim like Go `json.Number`.
    /// The caller supplies a valid literal; see [`Value::float`] and
    /// [`Value::from`] conversions for constructed numbers.
    Number(String),
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

impl Value {
    /// A number from a literal, preserved exactly (`"1E+2"` stays
    /// `"1E+2"`).
    pub fn number_literal(literal: impl Into<String>) -> Self {
        Value::Number(literal.into())
    }

    /// A constructed float, formatted as Go `encoding/json` formats a
    /// `float64` (`8192`, `0.7`, `1e+21`, `1e-7`). `NaN` and infinities
    /// become [`Value::Null`], matching the original's fallback.
    #[must_use]
    pub fn float(x: f64) -> Self {
        if x.is_finite() {
            Value::Number(format_go_float(x))
        } else {
            Value::Null
        }
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}

impl From<i64> for Value {
    fn from(n: i64) -> Self {
        Value::Number(n.to_string())
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::String(s.to_string())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::String(s)
    }
}

impl From<Vec<Value>> for Value {
    fn from(items: Vec<Value>) -> Self {
        Value::Array(items)
    }
}

impl From<Vec<(String, Value)>> for Value {
    fn from(members: Vec<(String, Value)>) -> Self {
        Value::Object(members)
    }
}

impl From<serde_json::Value> for Value {
    /// Converts a constructed `serde_json::Value`. Number literals come
    /// from `serde_json`'s own formatting, so an exponent literal it
    /// parsed (`1e2`) is already normalized (`1e+2`) before it gets
    /// here; parsed caller bodies that need byte-exact literals must
    /// not route through `serde_json`.
    fn from(value: serde_json::Value) -> Self {
        match value {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(b) => Value::Bool(b),
            serde_json::Value::Number(n) => Value::Number(n.to_string()),
            serde_json::Value::String(s) => Value::String(s),
            serde_json::Value::Array(items) => {
                Value::Array(items.into_iter().map(Value::from).collect())
            }
            serde_json::Value::Object(map) => {
                Value::Object(map.into_iter().map(|(k, v)| (k, Value::from(v))).collect())
            }
        }
    }
}

/// One flat priority table for every nesting level, exactly as the
/// original: top-level, tool, message and tool-arg keys share it, ties
/// break alphabetically, unknown keys sort after known ones.
fn key_priority(key: &str) -> Option<u8> {
    Some(match key {
        "model" | "type" | "role" | "id" | "path" | "command" => 0,
        "messages" | "input" | "function" | "content" | "offset" | "workdir" => 1,
        "instructions" | "name" | "tool_calls" | "tool_call_id" | "limit" | "timeout" => 2,
        "tools" | "description" | "background" => 3,
        "tool_choice" | "parameters" | "input_schema" => 4,
        "stream" | "properties" => 5,
        "store" | "required" => 6,
        "max_tokens" | "max_completion_tokens" | "max_output_tokens" => 7,
        "temperature" => 8,
        "top_p" => 9,
        "reasoning_effort" | "reasoning" => 10,
        _ => return None,
    })
}

/// The order Zen transforms append absent top-level keys: chat sets
/// stream then tools; responses sets `max_output_tokens`, store, stream,
/// tools. The combined sequence covers both.
const APPENDED_KEY_ORDER: [&str; 5] = [
    "max_output_tokens",
    "store",
    "stream",
    "tools",
    "stream_options",
];

fn compare_keys(a: &str, b: &str) -> Ordering {
    match (key_priority(a), key_priority(b)) {
        (Some(pa), Some(pb)) if pa != pb => pa.cmp(&pb),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        _ => a.cmp(b),
    }
}

/// Members with duplicate keys collapsed last-wins, as the Go map the
/// original marshals from.
fn deduped(members: &[(String, Value)]) -> Vec<(&str, &Value)> {
    let mut out: Vec<(&str, &Value)> = Vec::with_capacity(members.len());
    for (key, value) in members {
        if let Some(slot) = out.iter_mut().find(|(k, _)| *k == key.as_str()) {
            slot.1 = value;
        } else {
            out.push((key.as_str(), value));
        }
    }
    out
}

/// Append `value` as ordered JSON: object keys by the flat priority
/// table at every level, strings through unit 1's unescaped encoder.
pub fn append_ordered(dst: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => dst.extend_from_slice(b"null"),
        Value::Bool(true) => dst.extend_from_slice(b"true"),
        Value::Bool(false) => dst.extend_from_slice(b"false"),
        Value::Number(literal) => dst.extend_from_slice(literal.as_bytes()),
        Value::String(s) => append_json_string(dst, s),
        Value::Array(items) => {
            dst.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    dst.push(b',');
                }
                append_ordered(dst, item);
            }
            dst.push(b']');
        }
        Value::Object(members) => append_ordered_object(dst, members),
    }
}

fn append_ordered_object(dst: &mut Vec<u8>, members: &[(String, Value)]) {
    let mut entries = deduped(members);
    entries.sort_by(|a, b| compare_keys(a.0, b.0));
    dst.push(b'{');
    for (i, (key, value)) in entries.iter().enumerate() {
        if i > 0 {
            dst.push(b',');
        }
        append_json_string(dst, key);
        dst.push(b':');
        append_ordered(dst, value);
    }
    dst.push(b'}');
}

/// Ordered-marshal any value (priority sort at every level).
#[must_use]
pub fn ordered_marshal(value: &Value) -> Vec<u8> {
    let mut dst = Vec::with_capacity(4096);
    append_ordered(&mut dst, value);
    dst
}

/// Ordered-marshal a request body: top-level keys in caller order, then
/// transform-appended keys in append order, then any remaining keys
/// alphabetically. Nested objects use the priority table. An empty
/// `order` is plain priority sort everywhere.
#[must_use]
pub fn ordered_marshal_with_order(body: &[(String, Value)], order: &[String]) -> Vec<u8> {
    let mut dst = Vec::with_capacity(4096);
    if order.is_empty() {
        append_ordered_object(&mut dst, body);
        return dst;
    }
    let entries = deduped(body);
    let mut keys: Vec<&str> = Vec::new();
    for key in order {
        if entries.iter().any(|(k, _)| k == key) && !keys.contains(&key.as_str()) {
            keys.push(key.as_str());
        }
    }
    for key in APPENDED_KEY_ORDER {
        if entries.iter().any(|(k, _)| *k == key) && !keys.contains(&key) {
            keys.push(key);
        }
    }
    let mut rest: Vec<&str> = entries
        .iter()
        .map(|(k, _)| *k)
        .filter(|k| !keys.contains(k))
        .collect();
    rest.sort_unstable();
    keys.extend(rest);
    dst.push(b'{');
    for (i, key) in keys.iter().enumerate() {
        if i > 0 {
            dst.push(b',');
        }
        append_json_string(&mut dst, key);
        dst.push(b':');
        let value = entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| *v)
            .expect("key from entries");
        append_ordered(&mut dst, value);
    }
    dst.push(b'}');
    dst
}

/// The caller top-level key order for a sanitized body: first-seen
/// dedupe of its members, with `stream_options` appended last when
/// streaming and absent (handlers append it after sanitize, as the TS
/// original does).
#[must_use]
pub fn body_key_order(members: &[(String, Value)], stream: bool) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    for (key, _) in members {
        if !order.contains(key) {
            order.push(key.clone());
        }
    }
    if stream && !order.iter().any(|k| k == "stream_options") {
        order.push("stream_options".to_string());
    }
    order
}

/// Go `encoding/json` float64 formatting: shortest digits, decimal form
/// for `1e-6 <= |x| < 1e21`, exponent form outside it (`1e+21`, `1e-7`).
/// `NaN` and infinities format as `null`, matching the original's
/// marshal-error fallback.
///
/// The digits come from `serde_json`'s Ryu formatting, not Rust's
/// `Display`: both are shortest round-trip, but they break last-digit
/// ties differently, and Go's strconv follows Ryu (recorded fuzz case:
/// -937684554068452.2 in Go/Ryu, .3 in Rust `Display`).
#[must_use]
pub fn format_go_float(x: f64) -> String {
    if !x.is_finite() {
        return "null".to_string();
    }
    if x == 0.0 {
        return if x.is_sign_negative() {
            "-0".to_string()
        } else {
            "0".to_string()
        };
    }
    let ryu = serde_json::Number::from_f64(x).expect("finite").to_string();
    let (digits, exponent) = shortest_digits(&ryu);
    let mut out = String::new();
    if x < 0.0 {
        out.push('-');
    }
    if (-6..21).contains(&exponent) {
        let point = exponent + 1;
        if point <= 0 {
            out.push_str("0.");
            for _ in 0..-point {
                out.push('0');
            }
            out.push_str(&digits);
        } else if usize::try_from(point).unwrap_or(usize::MAX) >= digits.len() {
            out.push_str(&digits);
            for _ in 0..(usize::try_from(point).unwrap_or(0) - digits.len()) {
                out.push('0');
            }
        } else {
            let point = usize::try_from(point).unwrap_or(0);
            out.push_str(&digits[..point]);
            out.push('.');
            out.push_str(&digits[point..]);
        }
        return out;
    }
    out.push(digits.as_bytes()[0] as char);
    if digits.len() > 1 {
        out.push('.');
        out.push_str(&digits[1..]);
    }
    out.push('e');
    if exponent >= 0 {
        out.push('+');
    }
    out.push_str(&exponent.to_string());
    out
}

/// From a Ryu shortest string (`8192.0`, `0.7`, `1e+21`, `1.5e-7`), the
/// significant digits and the base-10 exponent of the leading digit.
fn shortest_digits(ryu: &str) -> (String, i32) {
    let text = ryu.strip_prefix('-').unwrap_or(ryu);
    let (mantissa, exp_part) = match text.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i32>().unwrap_or(0)),
        None => (text, 0),
    };
    let (int_part, frac_part) = match mantissa.split_once('.') {
        Some((i, f)) => (i, f),
        None => (mantissa, ""),
    };
    let all: String = [int_part, frac_part].concat();
    let first = all.find(|c: char| c != '0').unwrap_or(0);
    let digits: String = all[first..].trim_end_matches('0').to_string();
    let exponent = exp_part + i32::try_from(int_part.len()).unwrap_or(0)
        - 1
        - i32::try_from(first).unwrap_or(0);
    (digits, exponent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(members: Vec<(&str, Value)>) -> Value {
        Value::Object(
            members
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
    }

    fn text(bytes: Vec<u8>) -> String {
        String::from_utf8(bytes).expect("valid utf8")
    }

    #[test]
    fn caller_order_then_appended_then_alpha() {
        let body = vec![
            (
                "stream_options".into(),
                obj(vec![("include_usage", true.into())]),
            ),
            ("tools".into(), Value::Array(vec![])),
            ("stream".into(), true.into()),
            ("store".into(), true.into()),
            ("max_output_tokens".into(), 5i64.into()),
            ("model".into(), "m".into()),
            ("messages".into(), Value::Array(vec![])),
            ("zeta".into(), 1i64.into()),
            ("alpha".into(), 2i64.into()),
        ];
        let order = vec!["messages".to_string(), "model".to_string()];
        assert_eq!(
            text(ordered_marshal_with_order(&body, &order)),
            "{\"messages\":[],\"model\":\"m\",\"max_output_tokens\":5,\"store\":true,\"stream\":true,\"tools\":[],\"stream_options\":{\"include_usage\":true},\"alpha\":2,\"zeta\":1}"
        );
    }

    #[test]
    fn absent_only_order_is_not_priority_sort() {
        let body = vec![
            ("temperature".into(), Value::number_literal("0.7")),
            ("model".into(), "m".into()),
            ("stream".into(), true.into()),
            ("alpha".into(), 1i64.into()),
        ];
        assert_eq!(
            text(ordered_marshal_with_order(&body, &["absent".to_string()])),
            "{\"stream\":true,\"alpha\":1,\"model\":\"m\",\"temperature\":0.7}"
        );
    }

    #[test]
    fn empty_order_priority_sort_with_alpha_ties() {
        let value = obj(vec![
            ("reasoning_effort", "low".into()),
            ("reasoning", obj(vec![])),
            ("max_tokens", 1i64.into()),
            ("max_completion_tokens", 2i64.into()),
            ("messages", Value::Array(vec![])),
            ("model", "m".into()),
            ("zeta", 1i64.into()),
        ]);
        assert_eq!(
            text(ordered_marshal(&value)),
            "{\"model\":\"m\",\"messages\":[],\"max_completion_tokens\":2,\"max_tokens\":1,\"reasoning\":{},\"reasoning_effort\":\"low\",\"zeta\":1}"
        );
    }

    #[test]
    fn fingerprint_tool_definition_order() {
        let tool = obj(vec![
            (
                "function",
                obj(vec![
                    (
                        "parameters",
                        obj(vec![
                            ("required", Value::Array(vec!["filePath".into()])),
                            (
                                "properties",
                                obj(vec![("filePath", obj(vec![("type", "string".into())]))]),
                            ),
                            ("type", "object".into()),
                        ]),
                    ),
                    ("description", "Read a file".into()),
                    ("name", "read".into()),
                ]),
            ),
            ("type", "function".into()),
        ]);
        assert_eq!(
            text(ordered_marshal(&tool)),
            "{\"type\":\"function\",\"function\":{\"name\":\"read\",\"description\":\"Read a file\",\"parameters\":{\"type\":\"object\",\"properties\":{\"filePath\":{\"type\":\"string\"}},\"required\":[\"filePath\"]}}}"
        );
    }

    #[test]
    fn env_block_unescaped_and_duplicates_last_wins() {
        let value = obj(vec![
            (
                "messages",
                Value::Array(vec![obj(vec![
                    ("content", "<env>\nWorking directory: /tmp\n</env>".into()),
                    ("role", "system".into()),
                ])]),
            ),
            ("model", "first".into()),
            ("model", "second".into()),
        ]);
        assert_eq!(
            text(ordered_marshal(&value)),
            "{\"model\":\"second\",\"messages\":[{\"role\":\"system\",\"content\":\"<env>\\nWorking directory: /tmp\\n</env>\"}]}"
        );
    }

    #[test]
    fn number_literals_byte_exact() {
        let value = obj(vec![
            ("a", Value::number_literal("1e2")),
            ("b", Value::number_literal("1E+2")),
            ("c", Value::number_literal("0.10")),
            ("d", Value::number_literal("-0")),
            ("e", Value::number_literal("123456789012345678901234567890")),
            ("f", Value::number_literal("1e999")),
        ]);
        assert_eq!(
            text(ordered_marshal(&value)),
            "{\"a\":1e2,\"b\":1E+2,\"c\":0.10,\"d\":-0,\"e\":123456789012345678901234567890,\"f\":1e999}"
        );
    }

    #[test]
    fn body_key_order_dedupes_and_appends_stream_options() {
        let members = vec![
            ("model".to_string(), Value::Null),
            ("messages".to_string(), Value::Null),
            ("model".to_string(), Value::Null),
        ];
        assert_eq!(
            body_key_order(&members, true),
            vec!["model", "messages", "stream_options"]
        );
        assert_eq!(body_key_order(&members, false), vec!["model", "messages"]);
        let with_options = vec![("stream_options".to_string(), Value::Null)];
        assert_eq!(body_key_order(&with_options, true), vec!["stream_options"]);
    }

    #[test]
    fn go_float_formatting() {
        assert_eq!(format_go_float(8192.0), "8192");
        assert_eq!(format_go_float(0.7), "0.7");
        assert_eq!(format_go_float(1e21), "1e+21");
        assert_eq!(format_go_float(1e-7), "1e-7");
        assert_eq!(format_go_float(1e-6), "0.000001");
        assert_eq!(format_go_float(-0.0), "-0");
        assert_eq!(format_go_float(f64::NAN), "null");
        assert_eq!(format_go_float(f64::INFINITY), "null");
        // Ryu last-digit tie, as Go strconv chooses it.
        assert_eq!(
            format_go_float(-937_684_554_068_452.2),
            "-937684554068452.2"
        );
        assert_eq!(Value::float(f64::NAN), Value::Null);
    }

    #[test]
    fn serde_json_conversion() {
        let value = Value::from(serde_json::json!({"model": "m", "stream": true}));
        assert_eq!(
            text(ordered_marshal(&value)),
            "{\"model\":\"m\",\"stream\":true}"
        );
    }
}
