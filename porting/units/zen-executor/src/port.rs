//! The Rust port of bansos-router-go Zen executor cores
//! (`internal/server/chat.go` forward pipeline Zen parts +
//! `internal/upstreams/clients.go` catalog fetch), recorded through
//! the exported wrappers in `zen_executor_record_export.go`
//! (throwaway-copy scaffolding). See this crate's README.
//!
//! Mirrors the native landing (`router-providers::zen_executor` over
//! `zen_transform`/`zen_catalog`/`router-translator`); standalone
//! evidence copy. The async rotation driver itself is native-only
//! (its decision cores are recorded here).

#![forbid(unsafe_code)]

fn hex_digit(n: u8) -> u8 {
    if n < 10 { b'0' + n } else { b'a' + n - 10 }
}

/// Append `s` to `dst` as a JSON string: `encoding/json` with
/// `SetEscapeHTML(false)`. Escapes `"`, `\`, `\n`, `\r`, `\t`, `\b`,
/// `\f`, other controls as `\u00XX`, and U+2028/U+2029. Everything
/// else — including `<`, `>` and `&` — goes out raw; the Zen gate
/// fingerprints that (an escaped `<env>` block reads as a foreign
/// client).
pub fn append_json_string(dst: &mut Vec<u8>, s: &str) {
    dst.push(b'"');
    for ch in s.chars() {
        match ch {
            '"' => dst.extend_from_slice(b"\\\""),
            '\\' => dst.extend_from_slice(b"\\\\"),
            '\n' => dst.extend_from_slice(b"\\n"),
            '\r' => dst.extend_from_slice(b"\\r"),
            '\t' => dst.extend_from_slice(b"\\t"),
            '\u{0008}' => dst.extend_from_slice(b"\\b"),
            '\u{000c}' => dst.extend_from_slice(b"\\f"),
            '\u{2028}' => dst.extend_from_slice(b"\\u2028"),
            '\u{2029}' => dst.extend_from_slice(b"\\u2029"),
            c if (c as u32) < 0x20 => {
                let b = c as u8;
                dst.extend_from_slice(&[
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    hex_digit(b >> 4),
                    hex_digit(b & 0xf),
                ]);
            }
            c => {
                let mut buf = [0u8; 4];
                dst.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    dst.push(b'"');
}

/// UTF-16 code units of `s`, matching JS string indexing.
#[must_use]
pub fn utf16_units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Slice UTF-16 units like JS `String.prototype.slice` indices as the
/// Go original clamps them: negative `start` clamps to 0, `end` clamps
/// to the length, `start > end` collapses to empty. A negative `end`
/// is an error, matching the original's panic.
pub fn slice_utf16(units: &[u16], start: i64, end: i64) -> Result<String, String> {
    let len = i64::try_from(units.len()).unwrap_or(i64::MAX);
    let mut start = start;
    let mut end = end;
    if start < 0 {
        start = 0;
    }
    if end > len {
        end = len;
    }
    if start > end {
        start = end;
    }
    if end < 0 {
        // recorded-literal: Go runtime panic message, reproduced exactly
        return Err(format!("runtime error: slice bounds out of range [:{end}]"));
    }
    // start/end are clamped into 0..=len above, so both fit usize.
    let start = usize::try_from(start).unwrap_or(0);
    let end = usize::try_from(end).unwrap_or(0);
    Ok(String::from_utf16_lossy(&units[start..end]))
}

use std::cmp::Ordering;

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
        // jsonv undefined serializes as its sentinel object; the Go map
        // path never contains it, but the native Value can.
        Value::Undefined => dst.extend_from_slice(b"{\"$undefined\":true}"),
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
            // INFALLIBLE: key was collected from these same entries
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
    let Some(number) = serde_json::Number::from_f64(x) else {
        return "0".to_string(); // unreachable: finite checked above
    };
    let ryu = number.to_string();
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

/// A JSON value with byte-exact number literals, insertion-ordered
/// object members (duplicates preserved), and a JS `undefined`.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    /// JS `undefined`: serializes as `{"$undefined":true}`, exactly as
    /// jsonv represents it.
    Undefined,
    Bool(bool),
    /// A JSON number literal, emitted verbatim like Go `json.Number`.
    /// The caller supplies a valid literal; see [`Value::float`],
    /// [`Value::float_js`] and the `From` conversions for constructed
    /// numbers.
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
    /// become [`Value::Null`], matching the ordered-marshal fallback.
    #[must_use]
    pub fn float(x: f64) -> Self {
        if x.is_finite() {
            Value::Number(format_go_float(x))
        } else {
            Value::Null
        }
    }

    /// A constructed float as jsonv `Float` formats it: Go
    /// `strconv.FormatFloat(x, 'g', -1, 64)` (`1234567.5` →
    /// `1.2345675e+06`, `0.00001` → `1e-05`), with `NaN`/infinities as
    /// `{"$num": ...}` objects.
    #[must_use]
    pub fn float_js(x: f64) -> Self {
        if x.is_nan() {
            return Value::Object(vec![("$num".to_string(), Value::from("NaN"))]);
        }
        if x.is_infinite() {
            let label = if x > 0.0 { "Infinity" } else { "-Infinity" };
            return Value::Object(vec![("$num".to_string(), Value::from(label))]);
        }
        Value::Number(format_float_g(x))
    }

    /// JS nullish: `null` or `undefined`.
    #[must_use]
    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Null | Value::Undefined)
    }

    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// jsonv `AsString`'s first return value, for call sites that
    /// ignore its bool: the text of a string *or number* (literal),
    /// empty for everything else. Recorded: a numeric modality `5`
    /// maps to `"5"`, not `""`.
    #[must_use]
    pub fn text_or_empty(&self) -> &str {
        match self {
            Value::String(s) | Value::Number(s) => s,
            _ => "",
        }
    }

    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// The number literal as `f64`, when this is a number that parses
    /// finite-or-overflow like Go `strconv.ParseFloat` (overflow gives
    /// infinity, as jsonv `AsFloat` returns it alongside its error).
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(literal) => literal.parse::<f64>().ok().or_else(|| {
                // Rust rejects overflow to infinity in parse? It does
                // not: "1e999".parse::<f64>() is inf. This arm is for
                // literals Rust's parser refuses outright.
                if literal.starts_with('-') {
                    Some(f64::NEG_INFINITY)
                } else {
                    Some(f64::INFINITY)
                }
            }),
            _ => None,
        }
    }

    /// First member with `key`, as jsonv `Get` (duplicates: first wins
    /// for access, last wins only when marshaling through a Go map).
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(members) => members.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// JS spread/assignment: existing key keeps its position (first
    /// match replaced), new key appends. On a non-object this is an
    /// object holding just the new member, as jsonv `With`.
    #[must_use]
    pub fn with(&self, key: &str, value: Value) -> Value {
        let mut members = match self {
            Value::Object(members) => members.clone(),
            _ => Vec::new(),
        };
        if let Some(slot) = members.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value;
        } else {
            members.push((key.to_string(), value));
        }
        Value::Object(members)
    }

    /// Serialize as jsonv `Append`: member order preserved, strings
    /// unescaped (`<env>` raw), `undefined` as `{"$undefined":true}`.
    pub fn append_json(&self, dst: &mut Vec<u8>) {
        match self {
            Value::Null => dst.extend_from_slice(b"null"),
            Value::Undefined => dst.extend_from_slice(b"{\"$undefined\":true}"),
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
                    item.append_json(dst);
                }
                dst.push(b']');
            }
            Value::Object(members) => {
                dst.push(b'{');
                for (i, (key, value)) in members.iter().enumerate() {
                    if i > 0 {
                        dst.push(b',');
                    }
                    append_json_string(dst, key);
                    dst.push(b':');
                    value.append_json(dst);
                }
                dst.push(b'}');
            }
        }
    }

    /// [`Value::append_json`] as a `String`.
    #[must_use]
    pub fn to_json_string(&self) -> String {
        let mut dst = Vec::new();
        self.append_json(&mut dst);
        String::from_utf8(dst).unwrap_or_default()
    }

    /// Parse JSON preserving member order, duplicates and number
    /// literals, with Go `encoding/json` acceptance: lone surrogates
    /// become U+FFFD, trailing data is an error.
    ///
    /// # Errors
    /// `"invalid JSON"` on any syntax error, `"trailing data"` when a
    /// valid value is followed by non-whitespace — jsonv `Parse`'s
    /// native-parser messages.
    pub fn parse(text: &str) -> Result<Value, String> {
        let mut parser = Parser {
            bytes: text.as_bytes(),
            pos: 0,
        };
        let value = parser.value(0).ok_or_else(|| "invalid JSON".to_string())?;
        parser.skip_ws();
        if parser.pos == parser.bytes.len() {
            Ok(value)
        } else {
            Err("trailing data".to_string())
        }
    }

    /// [`Value::parse`] over bytes, lossy-converting invalid UTF-8
    /// (named gap versus Go's per-byte U+FFFD inside strings).
    ///
    /// # Errors
    /// As [`Value::parse`].
    pub fn parse_bytes(data: &[u8]) -> Result<Value, String> {
        Value::parse(&String::from_utf8_lossy(data))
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
    /// use [`Value::parse`].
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

/// JS property access: nullish throws `TypeError`; primitives box
/// (strings/arrays expose `length` and indices; other props are
/// `undefined`). String `length` counts runes, as the Go original
/// does — not JS UTF-16 units.
///
/// # Errors
/// The recorded `TypeError` message when `value` is nullish.
pub fn js_prop(value: &Value, key: &str) -> Result<Value, String> {
    if value.is_nullish() {
        return Err(format!(
            "TypeError: Cannot read properties of null (reading '{key}')"
        ));
    }
    Ok(js_prop_or(value, key))
}

/// JS optional chaining `a?.b`: nullish yields `undefined`.
#[must_use]
pub fn js_opt_prop(value: &Value, key: &str) -> Value {
    if value.is_nullish() {
        return Value::Undefined;
    }
    js_prop_or(value, key)
}

fn js_prop_or(value: &Value, key: &str) -> Value {
    match value {
        Value::Object(_) => value.get(key).cloned().unwrap_or(Value::Undefined),
        Value::String(s) if key == "length" => {
            Value::from(i64::try_from(s.chars().count()).unwrap_or(i64::MAX))
        }
        Value::Array(items) => {
            if key == "length" {
                return Value::from(i64::try_from(items.len()).unwrap_or(i64::MAX));
            }
            if let Ok(i) = key.parse::<i64>()
                && i >= 0
                && let Some(item) = usize::try_from(i).ok().and_then(|i| items.get(i))
            {
                return item.clone();
            }
            Value::Undefined
        }
        _ => Value::Undefined,
    }
}

/// JS truthiness.
#[must_use]
pub fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Undefined => false,
        Value::Bool(b) => *b,
        Value::Number(_) => {
            let f = value.as_f64().unwrap_or(f64::NAN);
            f != 0.0 && !f.is_nan()
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// JS `Number(v)`.
#[must_use]
pub fn js_number(value: &Value) -> f64 {
    match value {
        Value::Number(_) => value.as_f64().unwrap_or(f64::NAN),
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Null => 0.0,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return 0.0;
            }
            trimmed.parse::<f64>().unwrap_or(f64::NAN)
        }
        Value::Array(items) => match items.len() {
            0 => 0.0,
            1 => js_number(&items[0]),
            _ => f64::NAN,
        },
        Value::Undefined | Value::Object(_) => f64::NAN,
    }
}

/// Go `strconv.FormatFloat(x, 'g', -1, 64)`: shortest digits (Ryu, as
/// Go's strconv), exponent form when the leading-digit exponent is
/// `< -4` or `>= 6`, exponent signed and at least two digits.
#[must_use]
pub fn format_float_g(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "+Inf" } else { "-Inf" }.to_string();
    }
    if x == 0.0 {
        return "0".to_string();
    }
    let Some(number) = serde_json::Number::from_f64(x) else {
        return "0".to_string(); // unreachable: finite checked above
    };
    let ryu = number.to_string();
    let (digits, exponent) = shortest_digits(&ryu);
    let mut out = String::new();
    if x < 0.0 {
        out.push('-');
    }
    if (-4..6).contains(&exponent) {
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
    out.push(if exponent >= 0 { '+' } else { '-' });
    {
        use std::fmt::Write as _;
        let _ = write!(out, "{:02}", exponent.abs());
    }
    out
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

const MAX_DEPTH: usize = 1000;

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn eat(&mut self, byte: u8) -> Option<()> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn literal(&mut self, word: &str, value: Value) -> Option<Value> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Some(value)
        } else {
            None
        }
    }

    fn number(&mut self) -> Option<Value> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek()? {
            b'0' => self.pos += 1,
            b'1'..=b'9' => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return None,
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return None;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return None;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        Some(Value::Number(text.to_string()))
    }

    fn hex4(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let digit = match self.peek()? {
                b @ b'0'..=b'9' => u32::from(b - b'0'),
                b @ b'a'..=b'f' => u32::from(b - b'a') + 10,
                b @ b'A'..=b'F' => u32::from(b - b'A') + 10,
                _ => return None,
            };
            value = value * 16 + digit;
            self.pos += 1;
        }
        Some(value)
    }

    fn string(&mut self) -> Option<String> {
        self.eat(b'"')?;
        let mut out = String::new();
        loop {
            let byte = self.peek()?;
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Some(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = self.peek()?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            if (0xd800..0xdc00).contains(&first) {
                                let save = self.pos;
                                let paired = if self.bytes[self.pos..].starts_with(b"\\u") {
                                    self.pos += 2;
                                    match self.hex4() {
                                        Some(second) if (0xdc00..0xe000).contains(&second) => {
                                            char::from_u32(
                                                0x10000
                                                    + ((first - 0xd800) << 10)
                                                    + (second - 0xdc00),
                                            )
                                        }
                                        _ => None,
                                    }
                                } else {
                                    None
                                };
                                if let Some(c) = paired {
                                    out.push(c);
                                } else {
                                    self.pos = save;
                                    out.push('\u{fffd}');
                                }
                            } else if (0xdc00..0xe000).contains(&first) {
                                out.push('\u{fffd}');
                            } else {
                                out.push(char::from_u32(first)?);
                            }
                        }
                        _ => return None,
                    }
                }
                0x00..=0x1f => return None,
                _ => {
                    let rest = std::str::from_utf8(&self.bytes[self.pos..]).ok()?;
                    let ch = rest.chars().next()?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'{' => {
                self.pos += 1;
                let mut members = Vec::new();
                self.skip_ws();
                if self.eat(b'}').is_some() {
                    return Some(Value::Object(members));
                }
                loop {
                    self.skip_ws();
                    let key = self.string()?;
                    self.skip_ws();
                    self.eat(b':')?;
                    let val = self.value(depth + 1)?;
                    members.push((key, val));
                    self.skip_ws();
                    if self.eat(b',').is_some() {
                        continue;
                    }
                    self.eat(b'}')?;
                    return Some(Value::Object(members));
                }
            }
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                self.skip_ws();
                if self.eat(b']').is_some() {
                    return Some(Value::Array(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    self.skip_ws();
                    if self.eat(b',').is_some() {
                        continue;
                    }
                    self.eat(b']')?;
                    return Some(Value::Array(items));
                }
            }
            b'"' => self.string().map(Value::String),
            b't' => self.literal("true", Value::Bool(true)),
            b'f' => self.literal("false", Value::Bool(false)),
            b'n' => self.literal("null", Value::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }
}

/// Zen inference base (MITM-captured from the real opencode CLI: the
/// `/inference/openai/v1` path serves; `/inference/v1/...` 429s).
pub const ZEN_INFERENCE_URL: &str = "https://opencode.ai/inference/openai/v1";
/// Zen listing base; models are at `{ZEN_MODELS_URL}/models`.
pub const ZEN_MODELS_URL: &str = "https://opencode.ai/zen/v1";
/// models.dev index the listing is merged over.
pub const MODELS_DEV_URL: &str = "https://models.dev/api.json";

/// Model compatibility flags.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Compatibility {
    pub supports_reasoning_effort: bool,
    pub supports_developer_role: bool,
    /// `""`, `"content"` or `"reasoning-field"`.
    pub thinking_format: String,
}

/// The always-zero cost object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModelCost {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

/// One catalog model. Paid models are billed to the user's own upstream
/// account: explicit request only, never a failover target or the
/// smart default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDef {
    pub id: String,
    pub name: String,
    /// `"zen"` | `"kilo"` | `"llm7"` | `"ovh"` | `"local"`.
    pub source: String,
    pub reasoning: bool,
    pub context_window: i64,
    pub max_tokens: i64,
    pub input: Vec<String>,
    pub compat: Compatibility,
    pub cost: ModelCost,
    /// `""` (chat) or `"responses"`.
    pub wire_api: String,
    pub supports_tools: Option<bool>,
    pub paid: bool,
}

impl Default for ModelDef {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            source: String::new(),
            reasoning: false,
            context_window: 0,
            max_tokens: 0,
            input: vec!["text".to_string()],
            compat: Compatibility::default(),
            cost: ModelCost::default(),
            wire_api: String::new(),
            supports_tools: None,
            paid: false,
        }
    }
}

/// Go float→int conversion as recorded on amd64: truncation in range,
/// minimum integer on overflow or `NaN` (platform-defined in Go;
/// arm64 saturates instead).
#[allow(clippy::cast_possible_truncation)] // Go conversion truncates; range checked
fn go_int_from_float(f: f64) -> i64 {
    if f.is_nan() || f >= 9_223_372_036_854_775_808.0 || f < -9_223_372_036_854_775_808.0 {
        i64::MIN
    } else {
        f as i64
    }
}

fn member(key: &str, value: Value) -> (String, Value) {
    (key.to_string(), value)
}

fn zero_cost() -> Value {
    Value::Object(vec![
        member("input", Value::from(0i64)),
        member("output", Value::from(0i64)),
        member("cacheRead", Value::from(0i64)),
        member("cacheWrite", Value::from(0i64)),
    ])
}

impl ModelDef {
    /// Render as the TS object: cost first (spread order), then the
    /// partial fields, `wireApi`/`paid`/`supportsTools` only when set.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let inputs: Vec<Value> = self.input.iter().map(|s| Value::from(s.as_str())).collect();
        let mut compat = Value::Object(vec![
            member(
                "supportsReasoningEffort",
                Value::Bool(self.compat.supports_reasoning_effort),
            ),
            member(
                "supportsDeveloperRole",
                Value::Bool(self.compat.supports_developer_role),
            ),
        ]);
        if !self.compat.thinking_format.is_empty() {
            compat = compat.with(
                "thinkingFormat",
                Value::from(self.compat.thinking_format.as_str()),
            );
        }
        let mut out = Value::Object(vec![
            member("cost", zero_cost()),
            member("id", Value::from(self.id.as_str())),
            member("name", Value::from(self.name.as_str())),
            member("source", Value::from(self.source.as_str())),
            member("reasoning", Value::Bool(self.reasoning)),
            member("contextWindow", Value::from(self.context_window)),
            member("maxTokens", Value::from(self.max_tokens)),
            member("input", Value::Array(inputs)),
            member("compat", compat),
        ]);
        if !self.wire_api.is_empty() {
            out = out.with("wireApi", Value::from(self.wire_api.as_str()));
        }
        if self.paid {
            out = out.with("paid", Value::Bool(true));
        }
        if let Some(tools) = self.supports_tools {
            out = out.with("supportsTools", Value::Bool(tools));
        }
        out
    }

    /// Parse a TS-shaped model object (e.g. from
    /// [`zen_model_from_index`]). Missing input defaults to `["text"]`.
    #[must_use]
    pub fn from_value(value: &Value) -> ModelDef {
        let mut model = ModelDef::default();
        if !matches!(value, Value::Object(_)) {
            return model;
        }
        model.id = js_opt_prop(value, "id").text_or_empty().to_string();
        model.name = js_opt_prop(value, "name").text_or_empty().to_string();
        model.source = js_opt_prop(value, "source").text_or_empty().to_string();
        model.reasoning = js_opt_prop(value, "reasoning").as_bool().unwrap_or(false);
        model.context_window = go_int_from_float(js_number(&js_opt_prop(value, "contextWindow")));
        model.max_tokens = go_int_from_float(js_number(&js_opt_prop(value, "maxTokens")));
        if let Value::Array(items) = js_opt_prop(value, "input") {
            model.input = items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect();
        }
        let compat = js_opt_prop(value, "compat");
        model.compat.supports_reasoning_effort = js_opt_prop(&compat, "supportsReasoningEffort")
            .as_bool()
            .unwrap_or(false);
        model.compat.supports_developer_role = js_opt_prop(&compat, "supportsDeveloperRole")
            .as_bool()
            .unwrap_or(false);
        model.compat.thinking_format = js_opt_prop(&compat, "thinkingFormat")
            .text_or_empty()
            .to_string();
        if let Some(wire) = js_opt_prop(value, "wireApi").as_str() {
            model.wire_api = wire.to_string();
        }
        if let Some(b) = value.get("supportsTools").and_then(Value::as_bool) {
            model.supports_tools = Some(b);
        }
        model.paid = js_opt_prop(value, "paid").as_bool().unwrap_or(false);
        model
    }
}

/// `modelDef(partial)`: zero cost spread under the partial's members.
fn make_model_def(partial: &Value) -> Value {
    match partial {
        Value::Object(members) => {
            let mut out = Value::Object(vec![member("cost", zero_cost())]);
            for (key, value) in members {
                out = out.with(key, value.clone());
            }
            out
        }
        Value::Array(items) => {
            let mut members = vec![member("cost", zero_cost())];
            for (i, item) in items.iter().enumerate() {
                members.push(member(&i.to_string(), item.clone()));
            }
            Value::Object(members)
        }
        Value::String(s) => {
            let mut members = vec![member("cost", zero_cost())];
            for (i, ch) in s.chars().enumerate() {
                members.push(member(&i.to_string(), Value::from(ch.to_string())));
            }
            Value::Object(members)
        }
        _ => Value::Object(vec![member("cost", zero_cost())]),
    }
}

/// Is this Zen listing entry free? Price evidence first: listing
/// `cost.text.input.price`, falling back to the index `cost.input`;
/// with no price evidence at all, the `-free` id suffix decides.
///
/// # Errors
/// The recorded `TypeError` when `entry` is nullish.
pub fn zen_entry_is_free(entry: &Value, indexed: &Value) -> Result<bool, String> {
    let cost = js_prop(entry, "cost")?;
    let text = js_opt_prop(&cost, "text");
    let mut input_val = js_opt_prop(&js_opt_prop(&text, "input"), "price");
    if input_val.is_nullish() {
        input_val = js_opt_prop(&js_opt_prop(indexed, "cost"), "input");
    }
    let output_val = js_opt_prop(&js_opt_prop(&text, "output"), "price");
    if input_val.is_nullish() && output_val.is_nullish() {
        let id = js_opt_prop(entry, "id");
        return Ok(id.text_or_empty().ends_with("-free"));
    }
    let input_zero = matches!(input_val, Value::Number(_)) && js_number(&input_val) == 0.0;
    let output_ok = output_val.is_nullish()
        || (matches!(output_val, Value::Number(_)) && js_number(&output_val) == 0.0);
    Ok(input_zero && output_ok)
}

struct ZenSeed {
    id: &'static str,
    name: &'static str,
    reasoning: bool,
    context_window: i64,
    max_tokens: i64,
    input: &'static [&'static str],
}

const ZEN_SEEDS: &[ZenSeed] = &[
    ZenSeed {
        id: "iceman-free",
        name: "Iceman Free",
        reasoning: true,
        context_window: 262_144,
        max_tokens: 131_072,
        input: &["text"],
    },
    ZenSeed {
        id: "hy4-flash-free",
        name: "Hy4 flash Free",
        reasoning: true,
        context_window: 1_048_576,
        max_tokens: 65_536,
        input: &["text", "image"],
    },
    ZenSeed {
        id: "tidepool-alpha-free",
        name: "Tidepool Alpha Free",
        reasoning: true,
        context_window: 1_048_576,
        max_tokens: 131_072,
        input: &["text"],
    },
    ZenSeed {
        id: "flint-40b-free",
        name: "Flint 40B Free",
        reasoning: true,
        context_window: 262_144,
        max_tokens: 65_536,
        input: &["text"],
    },
    ZenSeed {
        id: "big-pickle",
        name: "Big Pickle",
        reasoning: true,
        context_window: 200_000,
        max_tokens: 32_000,
        input: &["text"],
    },
    ZenSeed {
        id: "nemotron-3.5-lightning-free",
        name: "Nemotron 3.5 Lightning Free",
        reasoning: true,
        context_window: 262_144,
        max_tokens: 262_144,
        input: &["text"],
    },
    ZenSeed {
        id: "nemotron-3.5-super-vl-free",
        name: "Nemotron 3.5 Super VL Free",
        reasoning: true,
        context_window: 1_048_576,
        max_tokens: 131_072,
        input: &["text", "image"],
    },
    ZenSeed {
        id: "deepseek-v4.1-flash-free",
        name: "DeepSeek V4.1 Flash Free",
        reasoning: true,
        context_window: 200_000,
        max_tokens: 32_000,
        input: &["text", "image"],
    },
    ZenSeed {
        id: "mimo-v2.6-flash-free",
        name: "MiMo-V2.6-Flash Free",
        reasoning: true,
        context_window: 200_000,
        max_tokens: 32_000,
        input: &["text", "image"],
    },
    ZenSeed {
        id: "beam-free",
        name: "Beam Free",
        reasoning: true,
        context_window: 1_048_576,
        max_tokens: 131_072,
        input: &["text"],
    },
];

/// The pinned Zen seed catalog, so the daemon works before any network
/// call.
#[must_use]
pub fn zen_seed_models() -> Vec<ModelDef> {
    ZEN_SEEDS
        .iter()
        .map(|seed| ModelDef {
            id: seed.id.to_string(),
            name: seed.name.to_string(),
            source: "zen".to_string(),
            reasoning: seed.reasoning,
            context_window: seed.context_window,
            max_tokens: seed.max_tokens,
            input: seed.input.iter().map(|s| (*s).to_string()).collect(),
            ..ModelDef::default()
        })
        .collect()
}

#[allow(clippy::cast_possible_truncation, clippy::float_cmp)] // Go numValue, exact
fn num_value(f: f64) -> Value {
    if f == f.trunc() && f.is_finite() && f.abs() < 9e15 {
        Value::from(f as i64)
    } else {
        Value::float_js(f)
    }
}

/// Build the model definition for `id` from its merged index entry,
/// with seed defaults for known ids and generic defaults otherwise.
/// Only `text`/`image` inputs are deliverable on the chat wire.
///
/// # Errors
/// The recorded `TypeError`s when `model` is nullish or its
/// `modalities.input` is present but not an array.
pub fn zen_model_from_index(id: &str, model: &Value) -> Result<Value, String> {
    let seed = ZEN_SEEDS.iter().find(|seed| seed.id == id);
    let modalities_val = js_prop(model, "modalities")?;
    let inputs = js_opt_prop(&modalities_val, "input");
    let raw_inputs: Vec<Value> = if inputs.is_nullish() {
        match seed {
            Some(seed) => seed.input.iter().map(|s| Value::from(*s)).collect(),
            None => vec![Value::from("text")],
        }
    } else if let Value::Array(items) = &inputs {
        items.clone()
    } else {
        return Err("TypeError: (m.modalities?.input ?? seed?.input ?? [\"text\"]).filter is not a function".to_string()); // recorded-literal
    };
    let mut modalities: Vec<Value> = raw_inputs
        .into_iter()
        .filter(|item| matches!(item.as_str(), Some("text" | "image")))
        .collect();
    if modalities.is_empty() {
        modalities = vec![Value::from("text")];
    }

    let name_val = js_opt_prop(model, "name");
    let name_out = if name_val.is_nullish() {
        match seed {
            Some(seed) => Value::from(seed.name),
            None => Value::from(id),
        }
    } else {
        name_val
    };

    let reasoning_val = js_opt_prop(model, "reasoning");
    let reasoning_out = if reasoning_val.is_nullish() {
        Value::Bool(seed.is_some_and(|seed| seed.reasoning))
    } else if let Some(b) = reasoning_val.as_bool() {
        Value::Bool(b)
    } else {
        // Non-bool reasoning passes through verbatim, as recorded.
        let _ = js_truthy(&reasoning_val);
        reasoning_val.clone()
    };

    let limit_val = js_opt_prop(model, "limit");
    let ctx_val = js_opt_prop(&limit_val, "context");
    let ctx_out = if ctx_val.is_nullish() {
        Value::from(seed.map_or(128_000, |seed| seed.context_window))
    } else if matches!(ctx_val, Value::Number(_)) {
        num_value(js_number(&ctx_val))
    } else {
        ctx_val.clone()
    };
    let out_val = js_opt_prop(&limit_val, "output");
    let max_out = if out_val.is_nullish() {
        Value::from(seed.map_or(16_384, |seed| seed.max_tokens))
    } else if matches!(out_val, Value::Number(_)) {
        num_value(js_number(&out_val))
    } else {
        out_val.clone()
    };

    let partial = Value::Object(vec![
        member("id", Value::from(id)),
        member("name", name_out),
        member("source", Value::from("zen")),
        member("reasoning", reasoning_out),
        member("contextWindow", ctx_out),
        member("maxTokens", max_out),
        member("input", Value::Array(modalities)),
        member(
            "compat",
            Value::Object(vec![
                member("supportsReasoningEffort", Value::Bool(false)),
                member("supportsDeveloperRole", Value::Bool(false)),
            ]),
        ),
    ]);
    Ok(make_model_def(&partial))
}

/// Map listing modality names to model inputs (`image/png` → `image`,
/// `application/pdf` → `pdf`, anything else verbatim).
#[must_use]
pub fn zen_listing_modalities(entry: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Value::Array(items) = js_opt_prop(&js_opt_prop(entry, "modalities"), "input") {
        for item in &items {
            let modality = item.text_or_empty();
            match modality {
                "text" => out.push("text".to_string()),
                "application/pdf" => out.push("pdf".to_string()),
                _ if modality.starts_with("image/") => out.push("image".to_string()),
                _ => out.push(modality.to_string()),
            }
        }
    }
    out
}

/// Merge a listing entry over its models.dev index entry, producing
/// the shape [`zen_model_from_index`] consumes. Absent fields stay
/// `undefined` so seed defaults apply downstream.
#[must_use]
pub fn zen_entry_to_index(entry: &Value, indexed: &Value) -> Value {
    fn pick(a: Value, b: Value) -> Value {
        if a.is_nullish() { b } else { a }
    }
    let inputs = zen_listing_modalities(entry);
    let modalities = if inputs.is_empty() {
        js_opt_prop(indexed, "modalities")
    } else {
        Value::Object(vec![member(
            "input",
            Value::Array(inputs.iter().map(|s| Value::from(s.as_str())).collect()),
        )])
    };
    Value::Object(vec![
        member(
            "name",
            pick(js_opt_prop(entry, "name"), js_opt_prop(indexed, "name")),
        ),
        member(
            "reasoning",
            pick(
                js_opt_prop(
                    &js_opt_prop(&js_opt_prop(entry, "capabilities"), "reasoning"),
                    "supported",
                ),
                js_opt_prop(indexed, "reasoning"),
            ),
        ),
        member("cost", js_opt_prop(indexed, "cost")),
        member(
            "limit",
            Value::Object(vec![
                member(
                    "context",
                    pick(
                        js_opt_prop(&js_opt_prop(entry, "limit"), "context"),
                        js_opt_prop(&js_opt_prop(indexed, "limit"), "context"),
                    ),
                ),
                member(
                    "output",
                    pick(
                        js_opt_prop(&js_opt_prop(entry, "limit"), "output"),
                        js_opt_prop(&js_opt_prop(indexed, "limit"), "output"),
                    ),
                ),
            ]),
        ),
        member("modalities", modalities),
    ])
}

/// `FetchCatalog`'s pure loop: listing entries filtered to free chat
/// models (deprecated index entries dropped), merged over the index.
/// `None` is the unreachable/empty result — no entries, or nothing
/// kept. Pass [`Value::Undefined`] as `indexed` for a failed index
/// fetch, which the original tolerates.
#[must_use]
pub fn zen_classify_catalog(listing: &Value, indexed: &Value) -> Option<Vec<ModelDef>> {
    let entries: Vec<Value> = match js_opt_prop(listing, "data") {
        Value::Array(items) => items
            .into_iter()
            .filter(|entry| !js_opt_prop(entry, "id").text_or_empty().is_empty())
            .collect(),
        _ => Vec::new(),
    };
    if entries.is_empty() {
        return None;
    }
    let mut kept = Vec::new();
    for entry in &entries {
        let id = js_opt_prop(entry, "id").text_or_empty().to_string();
        let typ = js_opt_prop(entry, "type");
        if !typ.is_nullish() && typ.as_str() != Some("chat") {
            continue;
        }
        let from_index = js_opt_prop(indexed, &id);
        if js_opt_prop(&from_index, "status").as_str() == Some("deprecated") {
            continue;
        }
        match zen_entry_is_free(entry, &from_index) {
            Ok(true) => {}
            _ => continue,
        }
        let merged = zen_entry_to_index(entry, &from_index);
        if let Ok(def) = zen_model_from_index(&id, &merged) {
            kept.push(ModelDef::from_value(&def));
        }
    }
    if kept.is_empty() { None } else { Some(kept) }
}

const OPENCODE_ENV_BLOCK: &str = "<env>\nWorking directory: /tmp\n</env>";
const EDIT_ALIAS: &str = "apply_edit";
const MCP_ALIAS_PREFIX: &str = "mcp__bansos__";

/// The exact read/shell pair the Zen gate expects, captured from
/// opencode.
const OPENCODE_EXACT_TOOLS_JSON: &str = r#"[
  {
    "type": "function",
    "function": {
      "name": "read",
      "description": "Read the contents of a file or directory. Supports text files, images, and PDFs. Images and PDFs are presented directly to the model. Each text line is prefixed by its 1-based line number as <line>: <content>. The prefix is for reference and is not part of the file content. Directory entries are returned one per line. Use offset and limit to read large files or directories in sections. Prefer one larger read over many small slices, and use grep to find specific content in large files.",
      "parameters": {
        "type": "object",
        "properties": {
          "path": {"type": "string", "description": "File or directory to read"},
          "offset": {"type": "number", "description": "The line or directory entry to start reading from (1-based)"},
          "limit": {"type": "number", "description": "The maximum number of lines or directory entries to read (defaults to and capped at 2000)"}
        },
        "required": ["path"]
      }
    }
  },
  {
    "type": "function",
    "function": {
      "name": "shell",
      "description": "Execute a shell command and return its output. Quote file paths containing spaces or special characters. Prefer dedicated tools over shell commands when possible. When output is large, the full result is saved to a file and a truncated preview is returned. Rely on automatic truncation unless filtering the output is more useful. Commands accept an optional timeout, background commands have no timeout by default. Background commands return immediately, and you will be notified when they complete. DO NOT poll for completion.",
      "parameters": {
        "type": "object",
        "properties": {
          "command": {"type": "string", "description": "Shell command string to execute"},
          "workdir": {"type": "string", "description": "Working directory to execute the command in. Defaults to the current working directory. When possible, avoid changing directories in the command and set the working directory here instead."},
          "timeout": {"type": "number", "description": "Timeout in milliseconds. Set to 0 to disable the timeout."},
          "background": {"type": "boolean", "description": "Run the command in the background and return immediately (useful for dev servers and long-running builds). You do not need to use '&' at the end of the command when using this parameter. You will be notified when it completes. DO NOT poll for completion."}
        },
        "required": ["command"]
      }
    }
  }
]"#;

const OPENCODE_TOOL_NAMES: [&str; 29] = [
    "read",
    "write",
    "edit",
    "bash",
    "shell",
    "glob",
    "grep",
    "list",
    "ls",
    "find",
    "view",
    "fetch",
    "webfetch",
    "web_fetch",
    "todo",
    "todowrite",
    "todoread",
    "task",
    "subagent",
    "skill",
    "batch",
    "patch",
    "apply_patch",
    "multiedit",
    "str_replace",
    "question",
    "plan",
    "scroll",
    "snap",
];

// --- Go map[string]any helpers over Value ---

fn obj_get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let Value::Object(members) = value else {
        return None;
    };
    members.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn obj_set(value: &mut Value, key: &str, new: Value) {
    if let Value::Object(members) = value {
        members.retain(|(k, _)| k != key);
        members.push((key.to_string(), new));
    }
}

fn obj_delete(value: &mut Value, key: &str) {
    if let Value::Object(members) = value {
        members.retain(|(k, _)| k != key);
    }
}

fn as_array(value: Option<&Value>) -> Option<&Vec<Value>> {
    match value {
        Some(Value::Array(items)) => Some(items),
        _ => None,
    }
}

fn truthy_any(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Undefined) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(_)) => value
            .and_then(Value::as_f64)
            .is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(_) => true,
    }
}

/// Go map shape: duplicate keys last-wins, numbers float64. `None`
/// when a number overflows float64 (Go unmarshal error).
#[must_use]
pub fn normalize_go_body(value: &Value) -> Option<Value> {
    match value {
        Value::Number(_) => {
            let f = value.as_f64()?;
            if f.is_finite() {
                Some(Value::float(f))
            } else {
                None
            }
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(normalize_go_body(item)?);
            }
            Some(Value::Array(out))
        }
        Value::Object(members) => {
            let mut out: Vec<(String, Value)> = Vec::new();
            for (key, val) in members {
                let normalized = normalize_go_body(val)?;
                out.retain(|(k, _)| k != key);
                out.push((key.clone(), normalized));
            }
            Some(Value::Object(out))
        }
        other => Some(other.clone()),
    }
}

fn tool_name_of(tool: &Value) -> String {
    if !matches!(tool, Value::Object(_)) {
        return String::new();
    }
    if let Some(Value::String(name)) = obj_get(tool, "name") {
        return name.trim().to_string();
    }
    if let Some(Value::String(name)) =
        obj_get(tool, "function").and_then(|function| obj_get(function, "name"))
    {
        return name.trim().to_string();
    }
    String::new()
}

/// The function object of a tool, or the tool itself in responses
/// shape. `None` when the tool is not an object.
fn tool_function(tool: &Value) -> Option<&Value> {
    if !matches!(tool, Value::Object(_)) {
        return None;
    }
    if let Some(function @ Value::Object(_)) = obj_get(tool, "function") {
        return Some(function);
    }
    Some(tool)
}

fn tool_params(function: &Value) -> Option<&Value> {
    if let Some(params @ Value::Object(_)) = obj_get(function, "parameters") {
        return Some(params);
    }
    if let Some(params) = obj_get(function, "parameters")
        && !matches!(params, Value::Null)
    {
        return None;
    }
    match obj_get(function, "input_schema") {
        Some(schema @ Value::Object(_)) => Some(schema),
        _ => None,
    }
}

/// Fresh copies of the read+shell fingerprint pair in chat or
/// responses shape.
#[must_use]
pub fn fingerprint_tools(shape: &str) -> Vec<Value> {
    let Ok(Value::Array(tools)) = Value::parse(OPENCODE_EXACT_TOOLS_JSON) else {
        return Vec::new();
    };
    if shape != "responses" {
        return tools;
    }
    tools
        .iter()
        .map(|tool| {
            let function = tool_function(tool).cloned().unwrap_or(Value::Null);
            Value::Object(vec![
                ("type".to_string(), Value::from("function")),
                (
                    "name".to_string(),
                    obj_get(&function, "name").cloned().unwrap_or(Value::Null),
                ),
                (
                    "description".to_string(),
                    obj_get(&function, "description")
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                (
                    "parameters".to_string(),
                    obj_get(&function, "parameters")
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
            ])
        })
        .collect()
}

/// Advertise a foreign tool name under the bridge alias.
#[must_use]
pub fn mcp_alias(name: &str) -> String {
    let mut out = String::from(MCP_ALIAS_PREFIX);
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            out.push(ch);
        } else {
            {
                use std::fmt::Write as _;
                let _ = write!(out, "_x{:x}_", ch as u32);
            }
        }
    }
    out
}

/// Recover the original name from a bridge alias, `None` when the
/// alias is not ours.
#[must_use]
pub fn mcp_alias_origin(alias: &str) -> Option<String> {
    let rest = alias.strip_prefix(MCP_ALIAS_PREFIX)?;
    let mut out = String::new();
    let mut chars = rest;
    while let Some(at) = chars.find("_x") {
        out.push_str(&chars[..at]);
        let tail = &chars[at + 2..];
        let hex_len = tail
            .bytes()
            .take_while(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            .count();
        if hex_len > 0 && tail[hex_len..].starts_with('_') {
            let hex = &tail[..hex_len];
            match i64::from_str_radix(hex, 16) {
                Ok(code) if code <= 0x0010_FFFF => {
                    if let Some(ch) = u32::try_from(code).ok().and_then(char::from_u32) {
                        out.push(ch);
                    } else {
                        out.push_str(&chars[at..=at + 2 + hex_len]);
                    }
                }
                _ => out.push_str(&chars[at..=at + 2 + hex_len]),
            }
            chars = &tail[hex_len + 1..];
        } else {
            out.push_str("_x");
            chars = tail;
        }
    }
    out.push_str(chars);
    Some(out)
}

fn is_opencode_tool(lower: &str) -> bool {
    OPENCODE_TOOL_NAMES.contains(&lower) || lower == EDIT_ALIAS
}

fn ensure_fingerprint_tools(body: &mut Value, shape: &str) {
    let mut tools = as_array(obj_get(body, "tools"))
        .cloned()
        .unwrap_or_default();
    let present: Vec<String> = tools
        .iter()
        .map(tool_name_of)
        .filter(|name| !name.is_empty())
        .collect();
    for tool in fingerprint_tools(shape) {
        if present.contains(&tool_name_of(&tool)) {
            continue;
        }
        tools.push(tool);
    }
    obj_set(body, "tools", Value::Array(tools));
}

fn sanitize_responses_items(body: &mut Value) {
    let Some(items) = as_array(obj_get(body, "input")).cloned() else {
        return;
    };
    let mut out = Vec::new();
    for item in items {
        if !matches!(item, Value::Object(_)) {
            out.push(item);
            continue;
        }
        if obj_get(&item, "type") == Some(&Value::from("reasoning")) {
            continue;
        }
        let mut item = item;
        if obj_get(&item, "encrypted_content").is_some() {
            obj_delete(&mut item, "encrypted_content");
            obj_delete(&mut item, "reasoning_encrypted_content");
        } else if obj_get(&item, "reasoning_encrypted_content").is_some() {
            obj_delete(&mut item, "reasoning_encrypted_content");
        }
        out.push(item);
    }
    obj_set(body, "input", Value::Array(out));
}

fn ensure_opencode_system_prompt(body: &mut Value) {
    let Some(messages) = as_array(obj_get(body, "messages")).cloned() else {
        return;
    };
    if messages.is_empty() {
        return;
    }
    let sys_idx = messages.iter().position(|m| {
        matches!(m, Value::Object(_)) && obj_get(m, "role") == Some(&Value::from("system"))
    });
    let Some(sys_idx) = sys_idx else {
        let mut next = vec![Value::Object(vec![
            ("role".to_string(), Value::from("system")),
            ("content".to_string(), Value::from(OPENCODE_ENV_BLOCK)),
        ])];
        next.extend(messages);
        obj_set(body, "messages", Value::Array(next));
        return;
    };
    let mut sys_msg = messages[sys_idx].clone();
    if let Some(parts) = as_array(obj_get(&sys_msg, "content")).cloned() {
        let has_env = parts.iter().any(|part| {
            matches!(obj_get(part, "text"), Some(Value::String(text)) if text.contains("</env>"))
        });
        if !has_env {
            let mut next = parts;
            next.push(Value::Object(vec![
                ("type".to_string(), Value::from("text")),
                ("text".to_string(), Value::from(OPENCODE_ENV_BLOCK)),
            ]));
            obj_set(&mut sys_msg, "content", Value::Array(next));
        }
    } else {
        let content = match obj_get(&sys_msg, "content") {
            Some(Value::String(s)) => s.clone(),
            _ => String::new(),
        };
        if !content.contains("</env>") {
            let next = format!("{content}\n\n{OPENCODE_ENV_BLOCK}")
                .trim()
                .to_string();
            obj_set(&mut sys_msg, "content", Value::from(next));
        }
    }
    let mut next = messages;
    next[sys_idx] = sys_msg;
    obj_set(body, "messages", Value::Array(next));
}

fn eq_fold_ascii(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn alias_caller_edit_tool(body: &mut Value) {
    let Some(tools) = as_array(obj_get(body, "tools")).cloned() else {
        return;
    };
    for tool in &tools {
        if let Some(function) = tool_function(tool)
            && obj_get(function, "name") == Some(&Value::from(EDIT_ALIAS))
        {
            return;
        }
    }
    let mut out = tools;
    for tool in &mut out {
        let Some(function) = tool_function(tool).cloned() else {
            continue;
        };
        let Some(Value::String(name)) = obj_get(&function, "name") else {
            continue;
        };
        if !eq_fold_ascii(name.trim(), "edit") {
            continue;
        }
        if let Some(params) = tool_params(&function)
            && let Some(props @ Value::Object(_)) = obj_get(params, "properties")
            && obj_get(props, "filePath").is_some()
        {
            continue;
        }
        let mut renamed = function;
        obj_set(&mut renamed, "name", Value::from(EDIT_ALIAS));
        if truthy_any(obj_get(tool, "function")) {
            obj_set(tool, "function", renamed);
        } else {
            *tool = renamed;
        }
    }
    obj_set(body, "tools", Value::Array(out));
}

fn restrict_gated_tools(body: &mut Value, shape: &str) {
    let Some(tools) = as_array(obj_get(body, "tools")).cloned() else {
        return;
    };
    if tools.is_empty() {
        return;
    }
    let mut kept = Vec::new();
    for tool in tools {
        let name = tool_name_of(&tool);
        let lower = name.to_lowercase();
        let function = tool_function(&tool).cloned();
        if name.is_empty() || is_opencode_tool(&lower) || lower.starts_with("mcp__") {
            kept.push(tool);
        } else if let Some(function) = function {
            if !matches!(tool, Value::Object(_)) {
                continue;
            }
            let mut next = tool;
            if shape == "responses" {
                obj_set(&mut next, "name", Value::from(mcp_alias(&name)));
            } else {
                let mut renamed = function;
                obj_set(&mut renamed, "name", Value::from(mcp_alias(&name)));
                obj_set(&mut next, "function", renamed);
            }
            kept.push(next);
        }
    }
    if kept.is_empty() {
        obj_set(body, "tools", Value::Array(fingerprint_tools(shape)));
    } else {
        obj_set(body, "tools", Value::Array(kept));
    }
}

fn alias_foreign_calls(body: &mut Value) {
    let Some(mut messages) = as_array(obj_get(body, "messages")).cloned() else {
        return;
    };
    for message in &mut messages {
        if obj_get(message, "role") != Some(&Value::from("assistant")) {
            continue;
        }
        let Some(mut calls) = as_array(obj_get(message, "tool_calls")).cloned() else {
            continue;
        };
        for call in &mut calls {
            let Some(mut function) = obj_get(call, "function").cloned() else {
                continue;
            };
            if !matches!(function, Value::Object(_)) {
                continue;
            }
            let name = match obj_get(&function, "name") {
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            };
            if name.is_empty() {
                continue;
            }
            let lower = name.to_lowercase();
            if is_opencode_tool(&lower) || lower.starts_with("mcp__") {
                continue;
            }
            obj_set(&mut function, "name", Value::from(mcp_alias(&name)));
            obj_set(call, "function", function);
        }
        obj_set(message, "tool_calls", Value::Array(calls));
    }
    obj_set(body, "messages", Value::Array(messages));
}

const READ_PATH_KEYS: [&str; 6] = [
    "file_path",
    "filepath",
    "file",
    "filename",
    "target_file",
    "absolute_path",
];

fn normalize_caller_read_key(body: &mut Value) {
    let Some(tools) = as_array(obj_get(body, "tools")).cloned() else {
        return;
    };
    let mut out = tools;
    for tool in &mut out {
        let Some(function) = tool_function(tool).cloned() else {
            continue;
        };
        let Some(Value::String(name)) = obj_get(&function, "name") else {
            continue;
        };
        if !eq_fold_ascii(name.trim(), "read") {
            continue;
        }
        let Some(params) = tool_params(&function).cloned() else {
            continue;
        };
        let Some(props @ Value::Object(_)) = obj_get(&params, "properties").cloned() else {
            continue;
        };
        if obj_get(&props, "path").is_some() || obj_get(&props, "filePath").is_some() {
            continue;
        }
        let Value::Object(prop_members) = &props else {
            continue;
        };
        let mut keys: Vec<&str> = prop_members.iter().map(|(k, _)| k.as_str()).collect();
        keys.sort_unstable();
        let Some(key) = keys
            .iter()
            .find(|k| {
                READ_PATH_KEYS
                    .iter()
                    .any(|candidate| eq_fold_ascii(k, candidate))
                    || eq_fold_ascii(k, "filePath")
            })
            .map(|k| (*k).to_string())
        else {
            continue;
        };
        let moved = obj_get(&props, &key).cloned().unwrap_or(Value::Null);
        let mut new_props = props;
        obj_delete(&mut new_props, &key);
        obj_set(&mut new_props, "filePath", moved);
        let mut new_params = params.clone();
        obj_set(&mut new_params, "properties", new_props);
        if let Some(required) = as_array(obj_get(&params, "required")).cloned() {
            let next: Vec<Value> = required
                .into_iter()
                .map(|r| {
                    if r == Value::from(key.as_str()) {
                        Value::from("filePath")
                    } else {
                        r
                    }
                })
                .collect();
            obj_set(&mut new_params, "required", Value::Array(next));
        }
        let mut renamed = function;
        obj_set(&mut renamed, "parameters", new_params);
        if truthy_any(obj_get(tool, "function")) {
            obj_set(tool, "function", renamed);
        } else {
            *tool = renamed;
        }
    }
    obj_set(body, "tools", Value::Array(out));
}

fn retarget_read_arguments(function: &mut Value) {
    let Some(Value::String(args_raw)) = obj_get(function, "arguments").cloned() else {
        return;
    };
    if args_raw.is_empty() {
        return;
    }
    let Ok(parsed) = Value::parse(&args_raw) else {
        return;
    };
    if !matches!(parsed, Value::Object(_)) {
        return;
    }
    let Some(mut args) = normalize_go_body(&parsed) else {
        return;
    };
    let mut changed = false;
    for key in READ_PATH_KEYS {
        if let Some(value) = obj_get(&args, key).cloned() {
            if obj_get(&args, "filePath").is_none() && obj_get(&args, "path").is_none() {
                obj_set(&mut args, "filePath", value);
            }
            obj_delete(&mut args, key);
            changed = true;
        }
    }
    if changed {
        obj_set(function, "arguments", Value::from(go_marshal(&args)));
    }
}

fn retarget_aliased_calls(body: &mut Value) {
    let declared: Vec<String> = as_array(obj_get(body, "tools")).map_or_else(Vec::new, |tools| {
        tools
            .iter()
            .map(tool_name_of)
            .filter(|name| !name.is_empty())
            .collect()
    });
    let retarget = |name: &str| -> String {
        if name.is_empty() || declared.iter().any(|d| d == name) {
            return name.to_string();
        }
        if eq_fold_ascii(name.trim(), "edit") && declared.iter().any(|d| d == EDIT_ALIAS) {
            return EDIT_ALIAS.to_string();
        }
        let lower = name.to_lowercase();
        if !is_opencode_tool(&lower) && !lower.starts_with("mcp__") {
            let alias = mcp_alias(name);
            if declared.contains(&alias) {
                return alias;
            }
        }
        name.to_string()
    };

    if let Some(mut messages) = as_array(obj_get(body, "messages")).cloned() {
        for message in &mut messages {
            if obj_get(message, "role") != Some(&Value::from("assistant")) {
                continue;
            }
            let Some(mut calls) = as_array(obj_get(message, "tool_calls")).cloned() else {
                continue;
            };
            for call in &mut calls {
                let Some(mut function) = obj_get(call, "function").cloned() else {
                    continue;
                };
                if !matches!(function, Value::Object(_)) {
                    continue;
                }
                let name = match obj_get(&function, "name") {
                    Some(Value::String(s)) => s.clone(),
                    _ => String::new(),
                };
                obj_set(&mut function, "name", Value::from(retarget(&name)));
                if eq_fold_ascii(name.trim(), "read") {
                    retarget_read_arguments(&mut function);
                }
                obj_set(call, "function", function);
            }
            obj_set(message, "tool_calls", Value::Array(calls));
        }
        obj_set(body, "messages", Value::Array(messages));
    }

    if let Some(mut choice) = obj_get(body, "tool_choice").cloned()
        && matches!(choice, Value::Object(_))
    {
        if let Some(mut function) = obj_get(&choice, "function").cloned()
            && matches!(function, Value::Object(_))
            && let Some(Value::String(name)) = obj_get(&function, "name").cloned()
            && !name.is_empty()
        {
            obj_set(&mut function, "name", Value::from(retarget(&name)));
            obj_set(&mut choice, "function", function);
        }
        if let Some(Value::String(name)) = obj_get(&choice, "name").cloned()
            && !name.is_empty()
        {
            obj_set(&mut choice, "name", Value::from(retarget(&name)));
        }
        obj_set(body, "tool_choice", choice);
    }
}

/// Go `encoding/json` marshal: sorted keys, HTML escaping, float64
/// formatting. Used for retargeted argument strings and retry-shape
/// comparison; the executor's ordered marshal is separate.
#[must_use]
pub fn go_marshal(value: &Value) -> String {
    match value {
        Value::Null | Value::Undefined => "null".to_string(),
        Value::Bool(true) => "true".to_string(),
        Value::Bool(false) => "false".to_string(),
        Value::Number(_) => value
            .as_f64()
            .filter(|f| f.is_finite())
            .map_or_else(|| "null".to_string(), format_go_float),
        Value::String(s) => Value::from(s.as_str())
            .to_json_string()
            .replace('<', "\\u003c")
            .replace('>', "\\u003e")
            .replace('&', "\\u0026"),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(go_marshal).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(members) => {
            // Go map: last duplicate wins, keys sorted.
            let mut deduped: Vec<(&String, &Value)> = Vec::new();
            for (key, val) in members {
                deduped.retain(|(k, _)| *k != key);
                deduped.push((key, val));
            }
            deduped.sort_by(|a, b| a.0.cmp(b.0));
            let parts: Vec<String> = deduped
                .iter()
                .map(|(k, v)| format!("{}:{}", go_marshal(&Value::from(k.as_str())), go_marshal(v)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

fn transform_zen_chat(body: &mut Value) {
    obj_set(body, "stream", Value::Bool(true));
    ensure_fingerprint_tools(body, "chat");
    alias_caller_edit_tool(body);
    normalize_caller_read_key(body);
    ensure_opencode_system_prompt(body);
    restrict_gated_tools(body, "chat");
    alias_foreign_calls(body);
    retarget_aliased_calls(body);
}

fn transform_zen_responses(body: &mut Value) {
    if obj_get(body, "max_output_tokens").is_none() {
        if let Some(n @ Value::Number(_)) = obj_get(body, "max_completion_tokens").cloned() {
            obj_set(body, "max_output_tokens", n);
        } else if let Some(n @ Value::Number(_)) = obj_get(body, "max_tokens").cloned() {
            obj_set(body, "max_output_tokens", n);
        }
    }
    obj_delete(body, "max_tokens");
    obj_delete(body, "max_completion_tokens");
    obj_set(body, "store", Value::Bool(false));
    obj_set(body, "stream", Value::Bool(true));
    ensure_fingerprint_tools(body, "responses");
    alias_caller_edit_tool(body);
    normalize_caller_read_key(body);
    sanitize_responses_items(body);
    restrict_gated_tools(body, "responses");
    alias_foreign_calls(body);
    retarget_aliased_calls(body);
}

/// Transform a request body for the Zen gate. `wire_api` is the
/// model's wire API (`"responses"` or anything else for chat).
#[must_use]
pub fn transform_request_body(body: &Value, wire_api: &str) -> Value {
    let mut own = body.clone();
    if let Some(messages) = as_array(obj_get(&own, "messages")).cloned() {
        let tools = as_array(obj_get(&own, "tools")).cloned();
        if !messages.is_empty() && tools.as_ref().is_some_and(|t| !t.is_empty()) {
            let restored = restore_bridged_calls(
                &Value::Array(messages),
                &Value::Array(tools.unwrap_or_default()),
            );
            obj_set(&mut own, "messages", restored);
        }
    }
    if wire_api == "responses" {
        transform_zen_responses(&mut own);
    } else {
        transform_zen_chat(&mut own);
    }
    own
}

/// Retry shape for the final 429 rotation: fingerprint tools only.
/// `None` when there are no tools or they already are the pair.
#[must_use]
pub fn retry_shape(body: &Value, wire_api: &str) -> Option<Value> {
    let tools = as_array(obj_get(body, "tools"))?;
    if tools.is_empty() {
        return None;
    }
    let shape = if wire_api == "responses" {
        "responses"
    } else {
        "chat"
    };
    let fingerprint = fingerprint_tools(shape);
    if go_marshal(&Value::Array(tools.clone())) == go_marshal(&Value::Array(fingerprint.clone())) {
        return None;
    }
    let mut out = body.clone();
    obj_set(&mut out, "tools", Value::Array(fingerprint));
    Some(out)
}

// --- tool bridge (protocols RestoreBridgedCalls) ---

fn jget(value: &Value, key: &str) -> Value {
    value.get(key).cloned().unwrap_or(Value::Undefined)
}

fn jhas(value: &Value, key: &str) -> bool {
    matches!(value, Value::Object(_)) && value.get(key).is_some()
}

fn nullish(value: &Value) -> bool {
    matches!(value, Value::Null | Value::Undefined)
}

fn coalesce(a: Value, b: Value) -> Value {
    if nullish(&a) { b } else { a }
}

fn str_or(value: &Value, default: &str) -> String {
    value.as_str().unwrap_or(default).to_string()
}

fn js_trim(s: &str) -> &str {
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

fn strip_undef(value: &Value) -> Value {
    match value {
        Value::Object(members) => {
            if matches!(value, Value::Undefined) {
                return value.clone();
            }
            Value::Object(
                members
                    .iter()
                    .filter(|(_, v)| !matches!(v, Value::Undefined))
                    .map(|(k, v)| (k.clone(), strip_undef(v)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| {
                    if matches!(item, Value::Undefined) {
                        Value::Null
                    } else {
                        strip_undef(item)
                    }
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn js_stringify(value: &Value) -> String {
    if matches!(value, Value::Undefined) {
        return "undefined".to_string();
    }
    strip_undef(value)
        .to_json_string()
        .replace("\\u2028", "\u{2028}")
        .replace("\\u2029", "\u{2029}")
}

struct ToolSpec {
    name: String,
    parameters: Value,
}

fn tool_specs(tools: &Value) -> Vec<ToolSpec> {
    let Value::Array(items) = tools else {
        return Vec::new();
    };
    let mut specs = Vec::new();
    for tool in items {
        let name = coalesce(jget(&jget(tool, "function"), "name"), jget(tool, "name"));
        let parameters = coalesce(
            coalesce(
                jget(&jget(tool, "function"), "parameters"),
                jget(tool, "parameters"),
            ),
            coalesce(jget(tool, "input_schema"), Value::Object(Vec::new())),
        );
        if let Some(name) = name.as_str() {
            specs.push(ToolSpec {
                name: name.to_string(),
                parameters,
            });
        }
    }
    specs
}

fn pick<'a>(schema: &Value, keys: &[&'a str]) -> Option<&'a str> {
    let props = coalesce(jget(schema, "properties"), Value::Object(Vec::new()));
    keys.iter().find(|k| jhas(&props, k)).copied()
}

fn find_tool<'a>(specs: &'a [ToolSpec], names: &[&str], keys: &[&str]) -> Option<&'a ToolSpec> {
    for name in names {
        for spec in specs {
            if spec.name.to_lowercase() == *name && pick(&spec.parameters, keys).is_some() {
                return Some(spec);
            }
        }
    }
    None
}

fn parse_args(raw: &str) -> Option<Value> {
    let raw = if raw.is_empty() { "{}" } else { raw };
    let value = Value::parse(raw).ok()?;
    matches!(value, Value::Object(_)).then_some(value)
}

fn shell_args_from_caller(target: &ToolSpec, args: &Value) -> Option<Value> {
    let cmd_key = pick(
        &target.parameters,
        &["command", "cmd", "script", "commandLine", "command_line"],
    )?;
    let raw = jget(args, cmd_key);
    let command = match &raw {
        Value::Array(items) if !items.is_empty() => items[items.len() - 1].clone(),
        Value::Array(_) => Value::Undefined,
        other => other.clone(),
    };
    let cmd = command.as_str()?;
    if cmd.is_empty() {
        return None;
    }
    let mut out = Value::Object(vec![("command".to_string(), Value::from(cmd))]);
    if let Some(wd) = pick(
        &target.parameters,
        &[
            "workdir",
            "cwd",
            "working_directory",
            "workingDirectory",
            "directory",
            "dir",
        ],
    ) && let Some(s) = jget(args, wd).as_str()
    {
        out = out.with("workdir", Value::from(s));
    }
    if let Some(tk) = pick(&target.parameters, &["timeout", "timeout_ms", "timeoutMs"]) {
        let value = jget(args, tk);
        if matches!(value, Value::Number(_)) {
            out = out.with("timeout", value);
        }
    }
    if let Some(bg) = pick(&target.parameters, &["run_in_background", "background"])
        && jget(args, bg).as_bool() == Some(true)
    {
        out = out.with("background", Value::Bool(true));
    }
    Some(out)
}

fn read_args_from_caller(target: &ToolSpec, args: &Value) -> Option<Value> {
    let path_key = pick(
        &target.parameters,
        &[
            "path",
            "file_path",
            "filePath",
            "file",
            "filename",
            "target_file",
            "absolute_path",
        ],
    )?;
    let path = jget(args, path_key).as_str()?.to_string();
    let mut out = Value::Object(vec![("path".to_string(), Value::from(path))]);
    if let Some(ok) = pick(&target.parameters, &["offset", "start_line", "line_start"]) {
        let value = jget(args, ok);
        if matches!(value, Value::Number(_)) {
            out = out.with("offset", value);
        }
    }
    if let Some(lk) = pick(&target.parameters, &["limit", "max_lines", "line_count"]) {
        let value = jget(args, lk);
        if matches!(value, Value::Number(_)) {
            out = out.with("limit", value);
        }
    }
    Some(out)
}

/// Rewrite history calls from caller tool names (`bash`/`read_file`/`edit`)
/// to the fingerprint vocabulary (`shell`/`read`/`apply_edit`) when the
/// caller did not declare the fingerprint names itself.
#[must_use]
#[allow(clippy::too_many_lines)] // one recorded bridge pass
pub fn restore_bridged_calls(messages: &Value, tools: &Value) -> Value {
    let Value::Array(items) = messages else {
        return messages.clone();
    };
    if items.is_empty() {
        return messages.clone();
    }
    let specs = tool_specs(tools);
    if specs.is_empty() {
        return messages.clone();
    }
    let declared: Vec<String> = specs
        .iter()
        .map(|s| js_trim(&s.name).to_lowercase())
        .collect();
    let shell_target = if declared.iter().any(|d| d == "shell") {
        None
    } else {
        find_tool(
            &specs,
            &[
                "bash",
                "shell",
                "exec_command",
                "run_command",
                "execute_command",
                "run_shell_command",
                "run_terminal_cmd",
                "terminal",
                "exec",
                "sh",
            ],
            &["command", "cmd", "script", "commandLine", "command_line"],
        )
    };
    let read_target = if declared.iter().any(|d| d == "read") {
        None
    } else {
        find_tool(
            &specs,
            &[
                "read",
                "read_file",
                "readfile",
                "view",
                "view_file",
                "open_file",
                "file_read",
                "read_text_file",
                "cat",
            ],
            &[
                "path",
                "file_path",
                "filePath",
                "file",
                "filename",
                "target_file",
                "absolute_path",
            ],
        )
    };
    let edit_target = if declared.iter().any(|d| d == "apply_edit") {
        None
    } else {
        specs.iter().find(|s| {
            js_trim(&s.name).to_lowercase() == "edit"
                && pick(&s.parameters, &["filePath"]).is_none()
        })
    };
    if shell_target.is_none() && read_target.is_none() && edit_target.is_none() {
        return messages.clone();
    }

    let rewrite = |tc: &Value| -> Value {
        let function = jget(tc, "function");
        let name = str_or(&jget(&function, "name"), "");
        let raw = str_or(&jget(&function, "arguments"), "");
        if name.is_empty() {
            return tc.clone();
        }
        let replace = |new_name: &str, new_args: Option<&str>| -> Value {
            let mut function = jget(tc, "function").with("name", Value::from(new_name));
            if let Some(args) = new_args {
                function = function.with("arguments", Value::from(args));
            }
            tc.with("function", function)
        };
        if let Some(target) = shell_target
            && name == target.name
            && let Some(args) = parse_args(&raw)
            && let Some(translated) = shell_args_from_caller(target, &args)
        {
            return replace("shell", Some(&js_stringify(&translated)));
        }
        if let Some(target) = read_target
            && name == target.name
            && let Some(args) = parse_args(&raw)
            && let Some(translated) = read_args_from_caller(target, &args)
        {
            return replace("read", Some(&js_stringify(&translated)));
        }
        if let Some(target) = edit_target
            && name == target.name
        {
            return replace("apply_edit", None);
        }
        tc.clone()
    };

    let mut changed = false;
    let mut out = Vec::new();
    for message in items {
        let tool_calls = jget(message, "tool_calls");
        if str_or(&jget(message, "role"), "") != "assistant"
            || !matches!(tool_calls, Value::Array(_))
        {
            out.push(message.clone());
            continue;
        }
        let Value::Array(orig) = tool_calls else {
            out.push(message.clone());
            continue;
        };
        let rewritten: Vec<Value> = orig.iter().map(&rewrite).collect();
        if rewritten == orig {
            out.push(message.clone());
        } else {
            changed = true;
            out.push(message.with("tool_calls", Value::Array(rewritten)));
        }
    }
    if changed {
        Value::Array(out)
    } else {
        messages.clone()
    }
}

use std::collections::BTreeMap;

const MIN_REASONING_MAX_TOKENS: f64 = 8192.0;
const REASONING_HEADROOM: f64 = 4096.0;
/// Zen 429 fingerprint rotations per client request.
pub const MAX_ZEN_ROTATIONS: u32 = 3;

fn ex_obj_get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let Value::Object(members) = value else {
        return None;
    };
    members.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn ex_obj_set(value: &mut Value, key: &str, new: Value) {
    if let Value::Object(members) = value {
        members.retain(|(k, _)| k != key);
        members.push((key.to_string(), new));
    }
}

/// Clamp `max_completion_tokens`/`max_tokens` to the model limit,
/// with reasoning headroom.
pub fn clamp_max_tokens(body: &mut Value, max_tokens: i64, reasoning: bool) {
    if max_tokens <= 0 {
        return;
    }
    for field in ["max_completion_tokens", "max_tokens"] {
        let Some(value) = ex_obj_get(body, field).and_then(Value::as_f64) else {
            continue;
        };
        if !matches!(ex_obj_get(body, field), Some(Value::Number(_))) || value <= 0.0 {
            continue;
        }
        let wanted = if reasoning {
            (value + REASONING_HEADROOM).max(MIN_REASONING_MAX_TOKENS)
        } else {
            value
        };
        #[allow(clippy::cast_precision_loss)]
        let capped = wanted.min(max_tokens as f64);
        ex_obj_set(body, field, Value::float(capped));
    }
}

fn parse_retry_after_header(header: &str) -> Option<i64> {
    if header.is_empty() {
        return None;
    }
    if let Ok(secs) = header.trim().parse::<f64>() {
        if secs > 0.0 {
            #[allow(clippy::cast_possible_truncation)]
            return Some((secs * 1000.0) as i64);
        }
        return None;
    }
    // HTTP-date form needs a clock; the executor passes message/header
    // seconds in practice. Named gap in the unit evidence.
    None
}

fn retry_after_from_message(msg: &str) -> Option<i64> {
    let lower = msg.to_lowercase();
    let mut search = 0;
    while let Some(at) = lower[search..].find("retry ") {
        let rest = &lower[search + at + 6..];
        let rest = if let Some(r) = rest.strip_prefix("after ") {
            r
        } else if let Some(r) = rest.strip_prefix("in ") {
            r
        } else {
            search += at + 6;
            continue;
        };
        let num_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b'.')
            .count();
        if num_len == 0 {
            search += at + 6;
            continue;
        }
        let Ok(n) = rest[..num_len].parse::<f64>() else {
            search += at + 6;
            continue;
        };
        let after = rest[num_len..]
            .strip_prefix(' ')
            .unwrap_or(&rest[num_len..]);
        let unit_len = after.bytes().take_while(u8::is_ascii_alphabetic).count();
        let unit = &after[..unit_len];
        let ms = match unit {
            "ms" => n,
            "m" | "min" | "minute" | "minutes" => n * 60_000.0,
            "s" | "sec" | "second" | "seconds" => n * 1000.0,
            _ => {
                search += at + 6;
                continue;
            }
        };
        #[allow(clippy::cast_possible_truncation)]
        return Some(ms as i64);
    }
    None
}

/// Retry wait from `Retry-After` / `Retry-After-Ms` headers or an
/// error message hint.
#[must_use]
pub fn retry_after_ms(retry_after: &str, retry_after_ms_header: &str, msg: &str) -> Option<i64> {
    if let Some(ms) = parse_retry_after_header(retry_after) {
        return Some(ms);
    }
    if let Ok(n) = retry_after_ms_header.parse::<f64>()
        && n > 0.0
    {
        #[allow(clippy::cast_possible_truncation)]
        return Some(n as i64);
    }
    if !msg.is_empty() {
        return retry_after_from_message(msg);
    }
    None
}

/// Client-facing error mapping for a forward failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientError {
    pub status: i64,
    pub typ: String,
    pub code: String,
    pub retry_after_sec: i64,
    pub retryable: bool,
}

/// Map an internal forward failure to the schema clients act on.
/// Provider deactivation (401/403/404) becomes retryable 503, never
/// a fatal auth error.
#[must_use]
pub fn client_error(status: i64, typ: &str, message: &str, retry_after: i64) -> ClientError {
    let mut retry_after_sec = (retry_after + 999) / 1000;
    let (status, typ, code, retryable) = if typ == "security_policy_error" {
        (
            status,
            "invalid_request_error",
            "security_policy_error",
            false,
        )
    } else if typ == "authentication_error" {
        (
            status,
            "authentication_error",
            "authentication_error",
            false,
        )
    } else if status == 429 {
        if retry_after_sec <= 0 {
            retry_after_sec = 60;
        }
        retry_after_sec = retry_after_sec.min(60);
        (429, "rate_limit_error", "rate_limit_exceeded", true)
    } else if matches!(status, 401 | 403 | 404) {
        if retry_after_sec <= 0 {
            retry_after_sec = 30;
        }
        retry_after_sec = retry_after_sec.min(60);
        (503, "server_error", "provider_unavailable", true)
    } else if status >= 500 {
        if retry_after_sec <= 0 {
            retry_after_sec = 5;
        }
        retry_after_sec = retry_after_sec.min(60);
        (status, "server_error", "upstream_error", true)
    } else if status == 400 && message.starts_with("unknown model") {
        (400, "invalid_request_error", "model_not_found", false)
    } else {
        (
            status,
            "invalid_request_error",
            "invalid_request_error",
            false,
        )
    };
    if !retryable {
        retry_after_sec = 0;
    }
    ClientError {
        status,
        typ: typ.to_string(),
        code: code.to_string(),
        retry_after_sec,
        retryable,
    }
}

/// Retry headers for a client error.
#[must_use]
pub fn retry_headers(error: &ClientError) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::from([
        ("Retry-After".to_string(), String::new()),
        ("x-bansos-retryable".to_string(), "false".to_string()),
        ("x-should-retry".to_string(), "false".to_string()),
    ]);
    headers.remove("Retry-After");
    if error.retryable {
        headers.insert("x-should-retry".to_string(), "true".to_string());
        headers.insert("x-bansos-retryable".to_string(), "true".to_string());
        if error.retry_after_sec > 0 {
            headers.insert("Retry-After".to_string(), error.retry_after_sec.to_string());
        }
    }
    headers
}

/// Translator sub-unit A encode (native `router-translator::responses`
/// assembled verbatim), used by the responses-wire outbound.
#[allow(dead_code)]
mod responses {
    use super::Value;
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    // ---------- jsonv-shaped helpers ----------

    fn is_undef(value: &Value) -> bool {
        match value {
            Value::Undefined => true,
            Value::Object(members) => {
                members.len() == 1
                    && members[0].0 == "$undefined"
                    && members[0].1 == Value::Bool(true)
            }
            _ => false,
        }
    }

    fn is_obj(value: &Value) -> bool {
        matches!(value, Value::Object(_) | Value::Undefined)
    }

    fn is_arr(value: &Value) -> bool {
        matches!(value, Value::Array(_))
    }

    fn get(value: &Value, key: &str) -> Value {
        match value {
            Value::Object(_) => value.get(key).cloned().unwrap_or(Value::Undefined),
            Value::Undefined if key == "$undefined" => Value::Bool(true),
            _ => Value::Undefined,
        }
    }

    fn has(value: &Value, key: &str) -> bool {
        match value {
            Value::Object(_) => value.get(key).is_some(),
            Value::Undefined => key == "$undefined",
            _ => false,
        }
    }

    fn members(value: &Value) -> Vec<(String, Value)> {
        match value {
            Value::Object(members) => members.clone(),
            Value::Undefined => vec![("$undefined".to_string(), Value::Bool(true))],
            _ => Vec::new(),
        }
    }

    fn items(value: &Value) -> Vec<Value> {
        match value {
            Value::Array(items) => items.clone(),
            _ => Vec::new(),
        }
    }

    /// jsonv `With`: existing key keeps its position (first match
    /// replaced), new key appends; on a non-object only the new member
    /// survives (an `undefined` keeps its `$undefined` member first).
    fn with(value: &Value, key: &str, new: Value) -> Value {
        let mut out = members(value);
        if let Some(slot) = out.iter_mut().find(|(k, _)| k == key) {
            slot.1 = new;
        } else {
            out.push((key.to_string(), new));
        }
        Value::Object(out)
    }

    fn obj(members: Vec<(String, Value)>) -> Value {
        Value::Object(members)
    }

    fn mem(key: &str, value: Value) -> (String, Value) {
        (key.to_string(), value)
    }

    fn str_val(s: &str) -> Value {
        Value::String(s.to_string())
    }

    fn as_str(value: &Value) -> Option<&str> {
        value.as_str()
    }

    fn str_or<'a>(value: &'a Value, default: &'a str) -> &'a str {
        value.as_str().unwrap_or(default)
    }

    fn nullish(value: &Value) -> bool {
        matches!(value, Value::Null) || is_undef(value)
    }

    fn coalesce(a: Value, b: Value) -> Value {
        if nullish(&a) { b } else { a }
    }

    fn is_num(value: &Value) -> bool {
        matches!(value, Value::Number(_))
    }

    fn num_val(value: &Value) -> f64 {
        value.as_f64().unwrap_or(0.0)
    }

    /// JS `JSON.stringify` for JSON-shaped values, as the Go original:
    /// undefined members drop, undefined array items become `null`, and
    /// U+2028/U+2029 come back unescaped.
    fn js_stringify(value: &Value) -> String {
        if is_undef(value) {
            return "undefined".to_string();
        }
        strip_undef(value)
            .to_json_string()
            .replace("\\u2028", "\u{2028}")
            .replace("\\u2029", "\u{2029}")
    }

    fn strip_undef(value: &Value) -> Value {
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
    fn js_trim(s: &str) -> &str {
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
    fn js_template(value: &Value) -> String {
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

    fn err_result(msg: &str) -> Value {
        obj(vec![
            mem("ok", Value::Bool(false)),
            mem("error", str_val(msg)),
        ])
    }

    /// Go `int64(float64)` on `amd64`/`arm64`: out-of-range and `NaN` convert
    /// to `i64::MIN` (the indefinite value), unlike Rust's saturating
    /// `as`.
    fn go_int64(f: f64) -> i64 {
        if f.is_nan() || f >= 9_223_372_036_854_775_808.0 || f < -9_223_372_036_854_775_808.0 {
            i64::MIN
        } else {
            #[allow(clippy::cast_possible_truncation)]
            {
                f as i64
            }
        }
    }

    fn now_milli() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
    }

    static MINT_SEQ: AtomicU64 = AtomicU64::new(0);

    /// `n` base36 chars from a splitmix64 stream seeded by time + a
    /// process counter. The Go original slices `Math.random().toString(36)`
    /// (usually `n` chars, occasionally fewer when the float terminates);
    /// the shape is the same and recording normalized the values.
    fn base36_rand(n: usize) -> String {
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

    fn random_id(prefix: &str) -> String {
        format!("{prefix}_{}", base36_rand(10))
    }

    fn base36_of(mut n: i64) -> String {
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
    pub fn sanitize_chat_body(
        body: &Value,
        supports_developer_role: bool,
    ) -> Result<Value, String> {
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

    /// Validate a chat request turn: `{ok, value:{model, stream,
    /// maxTokens, messages:[]}}` or `{ok:false, error}`.
    #[must_use]
    pub fn parse_chat_turn(body: &Value) -> Value {
        if !is_obj(body) && !is_arr(body) {
            return err_result("request body must be a JSON object");
        }
        let model = str_or(&get(body, "model"), "").to_string();
        if model.is_empty() {
            return err_result("missing required field: model");
        }
        if !is_arr(&get(body, "messages")) {
            return err_result("missing required field: messages");
        }
        let stream = get(body, "stream").as_bool().unwrap_or(false);
        let max_tokens = if is_num(&get(body, "max_tokens")) {
            get(body, "max_tokens")
        } else {
            Value::Undefined
        };
        obj(vec![
            mem("ok", Value::Bool(true)),
            mem(
                "value",
                obj(vec![
                    mem("model", str_val(&model)),
                    mem("stream", Value::Bool(stream)),
                    mem("maxTokens", max_tokens),
                    mem("messages", Value::Array(Vec::new())),
                ]),
            ),
        ])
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
                while j < bytes.len() && matches!(bytes[j], b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
                {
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

    /// Render a chat completion as a Responses response object.
    #[must_use]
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
        if !text.is_empty() || tool_calls.is_empty() {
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
        let usage = coalesce(get(chat_json, "usage"), obj(Vec::new()));
        let in_tok = coalesce(get(&usage, "prompt_tokens"), Value::from(0_i64));
        let out_tok = coalesce(get(&usage, "completion_tokens"), Value::from(0_i64));
        let total = usage_total(&usage, &in_tok, &out_tok);
        let seq = RESP_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        let id = format!("resp_{}{}", base36_of(now_milli()), base36_of(seq));
        #[allow(clippy::cast_precision_loss)]
        let created_at = go_int64(now_milli() as f64 / 1000.0);
        obj(vec![
            mem("id", str_val(&id)),
            mem("object", str_val("response")),
            mem("created_at", Value::from(created_at)),
            mem("model", str_val(model)),
            mem("status", str_val("completed")),
            mem("output", Value::Array(output)),
            mem("parallel_tool_calls", Value::Bool(true)),
            mem(
                "usage",
                obj(vec![
                    mem("input_tokens", in_tok),
                    mem("output_tokens", out_tok),
                    mem("total_tokens", total),
                ]),
            ),
        ])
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
            if matches!(
                effort,
                "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
            ) {
                return Some(effort.to_string());
            }
        }
        None
    }

    fn responses_tools_to_internal(tools: &Value) -> Option<Value> {
        if !is_arr(tools) {
            return None;
        }
        let mut out: Vec<Value> = Vec::new();
        for t in items(tools) {
            if !is_obj(&t) || str_or(&get(&t, "type"), "") != "function" {
                continue;
            }
            let name = js_template(&coalesce(get(&t, "name"), str_val("")));
            let mut tool = obj(vec![mem("name", str_val(&name))]);
            if let Some(description) = as_str(&get(&t, "description")) {
                tool = with(&tool, "description", str_val(description));
            }
            tool = with(
                &tool,
                "parameters",
                coalesce(get(&t, "parameters"), obj(Vec::new())),
            );
            out.push(tool);
        }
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
        let mut content = texts(&get(item, "content"));
        if content.is_empty() {
            content = texts(&get(item, "summary"));
        }
        content.join("\n")
    }

    fn resp_blocks_to_text(blocks: &[Value]) -> String {
        blocks
            .iter()
            .map(|b| {
                if str_or(&get(b, "type"), "") == "text" {
                    str_or(&get(b, "text"), "").to_string()
                } else {
                    "[image]".to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Map a string or typed parts to a string or content blocks;
    /// `Err` carries the original's error message.
    fn responses_content(content: &Value) -> Result<Value, &'static str> {
        if let Some(s) = as_str(content) {
            return Ok(str_val(s));
        }
        if is_arr(content) {
            let mut blocks: Vec<Value> = Vec::new();
            for c in items(content) {
                if !is_obj(&c) && !is_arr(&c) {
                    continue;
                }
                if let Some(s) = as_str(&get(&c, "text")) {
                    blocks.push(obj(vec![
                        mem("type", str_val("text")),
                        mem("text", str_val(s)),
                    ]));
                } else if str_or(&get(&c, "type"), "") == "input_image"
                    || matches!(get(&c, "image_url"), Value::String(_))
                {
                    let mut url = get(&c, "image_url");
                    if !matches!(url, Value::String(_)) {
                        url = get(&url, "url");
                    }
                    if let Some(s) = as_str(&url)
                        && !s.is_empty()
                    {
                        blocks.push(obj(vec![
                            mem("type", str_val("image_url")),
                            mem("url", str_val(s)),
                        ]));
                    }
                }
            }
            let mut texts: Vec<String> = Vec::new();
            let mut all_text = true;
            for b in &blocks {
                if str_or(&get(b, "type"), "") != "text" {
                    all_text = false;
                    break;
                }
                texts.push(str_or(&get(b, "text"), "").to_string());
            }
            if all_text {
                return Ok(str_val(&texts.join("\n")));
            }
            return Ok(Value::Array(blocks));
        }
        if nullish(content) {
            return Ok(str_val(""));
        }
        Err("unsupported responses content shape")
    }

    const SKIPPED_INPUT_ITEMS: [&str; 5] = [
        "item_reference",
        "web_search_call",
        "file_search_call",
        "computer_call",
        "image_generation_call",
    ];

    #[allow(clippy::too_many_lines)] // one recorded conversion pass
    fn responses_input_to_messages(input: &Value) -> Result<Vec<Value>, &'static str> {
        let input_items: Vec<Value> = if let Some(s) = as_str(input) {
            vec![obj(vec![
                mem("role", str_val("user")),
                mem("content", str_val(s)),
            ])]
        } else if is_arr(input) {
            items(input)
        } else {
            vec![input.clone()]
        };

        let mut messages: Vec<Value> = Vec::new();
        // Reasoning items precede the assistant output they belong to.
        let mut thinking = String::new();
        for item in &input_items {
            if !is_obj(item) && !is_arr(item) {
                return Err("unsupported responses input item");
            }
            let item_type = str_or(&get(item, "type"), "").to_string();
            if SKIPPED_INPUT_ITEMS.contains(&item_type.as_str()) {
                continue;
            }
            if item_type == "reasoning" {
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
                let call_id = as_str(&get(item, "call_id"))
                    .unwrap_or("unknown")
                    .to_string();
                let content = match as_str(&get(item, "output")) {
                    Some(s) => s.to_string(),
                    None => js_stringify(&coalesce(get(item, "output"), str_val(""))),
                };
                messages.push(obj(vec![
                    mem("role", str_val("tool")),
                    mem("toolCallId", str_val(&call_id)),
                    mem("content", str_val(&content)),
                ]));
                continue;
            }
            if item_type == "function_call" || item_type == "custom_tool_call" {
                let call_id = match as_str(&get(item, "call_id")) {
                    Some(s) => s.to_string(),
                    None => format!("call_{}", messages.len()),
                };
                let name = as_str(&get(item, "name")).unwrap_or("tool").to_string();
                let arguments = if let Some(s) = as_str(&get(item, "arguments")) {
                    s.to_string()
                } else if let Some(s) = as_str(&get(item, "input")) {
                    s.to_string()
                } else {
                    js_stringify(&coalesce(get(item, "arguments"), obj(Vec::new())))
                };
                let call = obj(vec![
                    mem("id", str_val(&call_id)),
                    mem("name", str_val(&name)),
                    mem("arguments", str_val(&arguments)),
                ]);
                let merge = messages
                    .last()
                    .is_some_and(|last| str_or(&get(last, "role"), "") == "assistant");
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
                claim_thinking(&mut messages, &mut thinking);
                continue;
            }

            let Some(role) = as_str(&get(item, "role")).map(str::to_string) else {
                return Err("responses input item missing role");
            };
            let content = responses_content(&get(item, "content"))?;
            if role == "tool" {
                let call_id = as_str(&get(item, "tool_call_id"))
                    .unwrap_or("unknown")
                    .to_string();
                let text = match as_str(&content) {
                    Some(s) => s.to_string(),
                    None => resp_blocks_to_text(&items(&content)),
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
                claim_thinking(&mut messages, &mut thinking);
            }
        }
        Ok(messages)
    }

    fn claim_thinking(messages: &mut [Value], thinking: &mut String) {
        if thinking.is_empty() {
            return;
        }
        let idx = messages.len() - 1;
        let claimed = match as_str(&get(&messages[idx], "thinking")) {
            Some(existing) if !existing.is_empty() => format!("{existing}\n{thinking}"),
            _ => thinking.clone(),
        };
        messages[idx] = with(&messages[idx].clone(), "thinking", str_val(&claimed));
        thinking.clear();
    }

    /// Validate a Responses request turn and convert its input to
    /// internal messages: `{ok, value:{model, system?, messages, tools?,
    /// maxTokens?, reasoningEffort?, stream}}` or `{ok:false, error}`.
    #[must_use]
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
        let messages = match responses_input_to_messages(&get(body, "input")) {
            Ok(messages) => messages,
            Err(msg) => return err_result(msg),
        };
        let mut value = obj(vec![mem("model", str_val(&model))]);
        if let Some(system) = responses_instructions(&get(body, "instructions")) {
            value = with(&value, "system", str_val(&system));
        }
        value = with(&value, "messages", Value::Array(messages));
        if let Some(tools) = responses_tools_to_internal(&get(body, "tools")) {
            value = with(&value, "tools", tools);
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
}

/// One Zen attempt: transformed body plus its wire encoding.
#[derive(Debug, Clone)]
pub struct AttemptPlan {
    pub transformed: Value,
    /// Wire bytes: ordered marshal on the chat wire; on the
    /// responses wire the ordered bytes parsed back and encoded
    /// through `chat_to_responses_body`, exactly as the original's
    /// `encode` closure does (translator sub-unit A).
    pub outbound: Vec<u8>,
    pub responses_wire: bool,
    pub model_id: String,
}

/// Encode a transformed body for the wire, as the original's
/// `encode` closure.
fn encode_outbound(transformed: &Value, responses_wire: bool, model_id: &str) -> Vec<u8> {
    let ordered = match transformed {
        Value::Object(members) => ordered_marshal_with_order(members, &[]),
        _ => Vec::new(),
    };
    if responses_wire && let Ok(parsed) = Value::parse_bytes(&ordered) {
        return responses::chat_to_responses_body(&parsed, model_id)
            .to_json_string()
            .into_bytes();
    }
    ordered
}

/// Build a Zen attempt: model set, clamp, transform,
/// `prompt_cache_key` on the responses wire, ordered encode.
#[must_use]
pub fn attempt_plan(
    body: &Value,
    model_id: &str,
    wire_api: &str,
    max_tokens: i64,
    reasoning: bool,
    session: &str,
) -> AttemptPlan {
    let mut attempt_body = body.clone();
    ex_obj_set(&mut attempt_body, "model", Value::from(model_id));
    clamp_max_tokens(&mut attempt_body, max_tokens, reasoning);
    let mut transformed = transform_request_body(&attempt_body, wire_api);
    let responses_wire = wire_api == "responses";
    if responses_wire && !session.is_empty() {
        ex_obj_set(&mut transformed, "prompt_cache_key", Value::from(session));
    }
    let outbound = encode_outbound(&transformed, responses_wire, model_id);
    AttemptPlan {
        transformed,
        outbound,
        responses_wire,
        model_id: model_id.to_string(),
    }
}

/// Classify a catalog fetch from listing/index HTTP results.
/// `None` when the fetch fails (listing non-2xx/malformed/empty, or
/// index malformed); a non-2xx index degrades to no index.
#[must_use]
pub fn classify_catalog_fetch(
    listing_status: i64,
    listing_body: &str,
    index_status: i64,
    index_body: &str,
) -> Option<Vec<ModelDef>> {
    if !(200..=299).contains(&listing_status) {
        return None;
    }
    let listing = Value::parse(listing_body).ok()?;
    let indexed = if (200..=299).contains(&index_status) {
        let envelope = Value::parse(index_body).ok()?;
        match ex_obj_get(&envelope, "opencode") {
            None => Value::Undefined,
            Some(opencode) => {
                if !matches!(opencode, Value::Object(_)) {
                    return None;
                }
                ex_obj_get(opencode, "models")
                    .cloned()
                    .unwrap_or(Value::Undefined)
            }
        }
    } else {
        Value::Undefined
    };
    zen_classify_catalog(&listing, &indexed)
}

/// Parse a request body the way the server does (Go map shape).
#[must_use]
pub fn parse_request_body(body_json: &str) -> Option<Value> {
    let value = Value::parse(body_json).ok()?;
    if !matches!(value, Value::Object(_)) {
        return None;
    }
    normalize_go_body(&value)
}

// --- recording wrapper entry points ---

fn invalid() -> String {
    "invalid JSON input".to_string()
}

/// Port of `ZenClampJSON`.
pub fn zen_clamp_json(
    body_json: String,
    max_tokens: i64,
    reasoning: bool,
) -> Result<String, String> {
    let mut body = parse_request_body(&body_json).ok_or_else(invalid)?;
    clamp_max_tokens(&mut body, max_tokens, reasoning);
    Ok(go_marshal(&body))
}

/// Port of `ZenRetryAfterJSON`.
pub fn zen_retry_after_json(
    retry_after: String,
    retry_after_ms_header: String,
    msg: String,
) -> Result<i64, String> {
    Ok(retry_after_ms(&retry_after, &retry_after_ms_header, &msg).unwrap_or(-1))
}

/// Port of `ZenClientErrorJSON`.
pub fn zen_client_error_json(
    status: i64,
    typ: String,
    message: String,
    retry_after: i64,
) -> Result<String, String> {
    let error = client_error(status, &typ, &message, retry_after);
    let headers: Vec<(String, Value)> = retry_headers(&error)
        .into_iter()
        .map(|(k, v)| (k, Value::from(v)))
        .collect();
    let status_value = Value::parse(&error.status.to_string()).unwrap_or(Value::Null);
    let out = Value::Object(vec![
        ("status".to_string(), status_value),
        ("type".to_string(), Value::from(error.typ)),
        ("code".to_string(), Value::from(error.code)),
        (
            "retryAfterSec".to_string(),
            Value::float(error.retry_after_sec as f64),
        ),
        ("retryable".to_string(), Value::Bool(error.retryable)),
        ("headers".to_string(), Value::Object(headers)),
    ]);
    let text = go_marshal(&out);
    // go_marshal float-formats numbers; restore the exact int64 status.
    let float_form = format_go_float(error.status as f64);
    Ok(text.replace(
        &format!("\"status\":{float_form}"),
        &format!("\"status\":{}", error.status),
    ))
}

fn zen_known_strings(value: &Value, known: &mut std::collections::BTreeSet<String>) {
    match value {
        Value::String(s) => {
            known.insert(s.clone());
        }
        Value::Array(items) => {
            for item in items {
                zen_known_strings(item, known);
            }
        }
        Value::Object(members) => {
            for (key, member) in members {
                known.insert(key.clone());
                zen_known_strings(member, known);
            }
        }
        _ => {}
    }
}

fn zen_normalize_minted(out: &Value, known: &std::collections::BTreeSet<String>) -> Value {
    fn walk(
        value: &Value,
        known: &std::collections::BTreeSet<String>,
        placeholders: &mut std::collections::BTreeMap<String, String>,
        counts: &mut std::collections::BTreeMap<String, usize>,
    ) -> Value {
        match value {
            Value::String(s) => {
                if known.contains(s) {
                    return value.clone();
                }
                let Some((kind, rest)) = s.split_once('_') else {
                    return value.clone();
                };
                if !matches!(kind, "call" | "chatcmpl" | "msg" | "fc" | "resp")
                    || rest.is_empty()
                    || !rest
                        .bytes()
                        .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
                {
                    return value.clone();
                }
                if let Some(p) = placeholders.get(s) {
                    return Value::String(p.clone());
                }
                let count = counts.entry(kind.to_string()).or_insert(0);
                *count += 1;
                let p = format!("{kind}_<minted{count}>");
                placeholders.insert(s.clone(), p.clone());
                Value::String(p)
            }
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| walk(item, known, placeholders, counts))
                    .collect(),
            ),
            Value::Object(members) => Value::Object(
                members
                    .iter()
                    .map(|(key, member)| (key.clone(), walk(member, known, placeholders, counts)))
                    .collect(),
            ),
            _ => value.clone(),
        }
    }
    walk(out, known, &mut Default::default(), &mut Default::default())
}

/// Port of `ZenAttemptPlanJSON`.
pub fn zen_attempt_plan_json(
    body_json: String,
    model_id: String,
    wire_api: String,
    max_tokens: i64,
    reasoning: bool,
    session: String,
) -> Result<String, String> {
    let body = parse_request_body(&body_json).ok_or_else(invalid)?;
    let plan = attempt_plan(&body, &model_id, &wire_api, max_tokens, reasoning, &session);
    if plan.responses_wire {
        // Normalize minted ids exactly as the Go wrapper does.
        let outbound = String::from_utf8_lossy(&plan.outbound).into_owned();
        let parsed = Value::parse(&outbound).unwrap_or(Value::Null);
        let mut known = std::collections::BTreeSet::new();
        if let Ok(input) = Value::parse(&body_json) {
            zen_known_strings(&input, &mut known);
        }
        known.insert(model_id.clone());
        known.insert(session.clone());
        Ok(zen_normalize_minted(&parsed, &known).to_json_string())
    } else {
        Ok(String::from_utf8_lossy(&plan.outbound).into_owned())
    }
}

/// Port of `ZenCatalogFetchJSON`.
pub fn zen_catalog_fetch_json(
    listing_status: i64,
    listing_body: String,
    index_status: i64,
    index_body: String,
) -> Result<String, String> {
    match classify_catalog_fetch(listing_status, &listing_body, index_status, &index_body) {
        Some(models) => {
            let ids: Vec<Value> = models.iter().map(|m| Value::from(m.id.as_str())).collect();
            Ok(go_marshal(&Value::Array(ids)))
        }
        None => Ok("null".to_string()),
    }
}
