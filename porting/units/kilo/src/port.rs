//! Kilo unit port (assembled from native kilo.rs + value/model core).
#![forbid(unsafe_code)]
#![allow(dead_code)]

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
pub(crate) fn shortest_digits(ryu: &str) -> (String, i32) {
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
                _ if byte.is_ascii() => {
                    out.push(byte as char);
                    self.pos += 1;
                }
                _ => {
                    // Decode one char from at most 4 bytes; validating
                    // the whole remaining input per char is O(n^2) and
                    // wedged catalog parsing on device.
                    let end = (self.pos + 4).min(self.bytes.len());
                    let mut ch = None;
                    for cut in self.pos + 1..=end {
                        if let Ok(s) = std::str::from_utf8(&self.bytes[self.pos..cut])
                            && let Some(c) = s.chars().next()
                            && c.len_utf8() == cut - self.pos
                        {
                            ch = Some(c);
                            break;
                        }
                    }
                    let ch = ch?;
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
    if f.is_nan() || f >= -(i64::MIN as f64) || f < i64::MIN as f64 {
        i64::MIN
    } else {
        f as i64
    }
}

pub(crate) fn member(key: &str, value: Value) -> (String, Value) {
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
pub(crate) fn make_model_def(partial: &Value) -> Value {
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

#[allow(clippy::cast_possible_truncation, clippy::float_cmp)] // Go numValue, exact
pub(crate) fn num_value(f: f64) -> Value {
    if f == f.trunc() && f.is_finite() && f.abs() < 9e15 {
        Value::from(f as i64)
    } else {
        Value::float_js(f)
    }
}

use std::collections::BTreeMap;

/// Kilo gateway chat endpoint.
pub const KILO_CHAT_URL: &str = "https://api.kilo.ai/api/gateway/chat/completions";
/// Kilo gateway model listing.
pub const KILO_CATALOG_URL: &str = "https://api.kilo.ai/api/gateway/models";

fn includes_str(value: &Value, want: &str) -> Result<bool, String> {
    match value {
        Value::Array(items) => Ok(items.iter().any(|item| item.as_str() == Some(want))),
        Value::String(s) => Ok(s.contains(want)),
        _ => Err("TypeError: includes is not a function".to_string()),
    }
}

/// Is this Kilo listing entry free? Zero prompt+completion pricing, or
/// (when pricing is absent/unparseable) the `:free` id suffix.
///
/// # Errors
/// The recorded `TypeError`s when `model` is nullish or its `id` is
/// not a string on the suffix path.
pub fn kilo_is_free(model: &Value) -> Result<bool, String> {
    let pricing = js_prop(model, "pricing")?;
    let prompt = js_number(&js_opt_prop(&pricing, "prompt"));
    let completion = js_number(&js_opt_prop(&pricing, "completion"));
    if !prompt.is_finite() || !completion.is_finite() {
        let id = js_prop(model, "id")?;
        let Some(id) = id.as_str() else {
            return Err("TypeError: m.id.endsWith is not a function".to_string());
        };
        return Ok(id.ends_with(":free"));
    }
    #[allow(clippy::float_cmp)] // recorded exact zero comparison
    Ok(prompt == 0.0 && completion == 0.0)
}

/// Is this a chat model? Missing/non-array output modalities count as
/// chat; otherwise exactly `["text"]`.
///
/// # Errors
/// The recorded `TypeError` when `model` is nullish.
pub fn kilo_is_chat(model: &Value) -> Result<bool, String> {
    let arch = js_prop(model, "architecture")?;
    let out = js_opt_prop(&arch, "output_modalities");
    let Value::Array(items) = &out else {
        return Ok(true);
    };
    if items.len() != 1 {
        return Ok(false);
    }
    Ok(items[0].as_str() == Some("text"))
}

/// Build the model definition for a Kilo listing entry.
///
/// # Errors
/// The recorded `TypeError`s when `model` is nullish or
/// `input_modalities` / `supported_parameters` have no `includes`.
pub fn kilo_model(model: &Value, paid: Option<bool>) -> Result<Value, String> {
    let arch = js_prop(model, "architecture")?;
    let mut modalities = js_opt_prop(&arch, "input_modalities");
    if modalities.is_nullish() {
        modalities = Value::Array(Vec::new());
    }
    let has_image = includes_str(&modalities, "image")?;
    let input = if has_image {
        Value::Array(vec![Value::from("text"), Value::from("image")])
    } else {
        Value::Array(vec![Value::from("text")])
    };
    let mut ctx_val = js_prop(model, "context_length")?;
    if ctx_val.is_nullish() {
        ctx_val = js_opt_prop(&js_opt_prop(model, "top_provider"), "context_length");
    }
    if ctx_val.is_nullish() {
        ctx_val = Value::from(0i64);
    }
    let context = js_number(&ctx_val);
    let mut out_val = js_opt_prop(&js_opt_prop(model, "top_provider"), "max_completion_tokens");
    if out_val.is_nullish() {
        out_val = Value::from(0i64);
    }
    let output = js_number(&out_val);
    let params = js_opt_prop(model, "supported_parameters");
    let id = js_opt_prop(model, "id");
    let mut name = js_opt_prop(model, "name");
    if !js_truthy(&name) {
        name = id.clone();
    }
    let reasoning = if params.is_nullish() {
        false
    } else {
        includes_str(&params, "reasoning")?
    };
    let context_window = if context > 0.0 { context } else { 200_000.0 };
    let max_tokens = if output > 0.0 { output } else { 32_768.0 };
    let mut partial = Value::Object(vec![
        member("id", id),
        member("name", name),
        member("source", Value::from("kilo")),
        member("reasoning", Value::Bool(reasoning)),
        member("contextWindow", num_value(context_window)),
        member("maxTokens", num_value(max_tokens)),
        member("input", input),
        member(
            "compat",
            Value::Object(vec![
                member("supportsReasoningEffort", Value::Bool(false)),
                member("supportsDeveloperRole", Value::Bool(false)),
            ]),
        ),
    ]);
    if paid == Some(true) {
        partial = partial.with("paid", Value::Bool(true));
    }
    if js_truthy(&params) {
        let tools = includes_str(&params, "tools")?;
        partial = partial.with("supportsTools", Value::Bool(tools));
    }
    Ok(make_model_def(&partial))
}

fn j_string<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).map_or("", Value::text_or_empty)
}

/// Classify a fetched Kilo listing (`FetchCatalog`'s pure loop):
/// chat + free entries, `:free`-twin dedupe, extra ids (paid listed
/// extras gated `paid`, dropped `:free`/`/free` promos offered).
/// `None` is the recorded ok=false (non-2xx, malformed, nothing kept).
#[must_use]
pub fn kilo_classify_catalog(
    status: i64,
    body: &str,
    extra_ids: &[String],
) -> Option<Vec<ModelDef>> {
    if !(200..=299).contains(&status) {
        return None;
    }
    let listing = Value::parse(body).ok()?;
    let data = js_opt_prop(&listing, "data");
    let entries: Vec<Value> = match &data {
        Value::Array(items) => items.clone(),
        _ => Vec::new(),
    };
    let live: Vec<Value> = entries
        .into_iter()
        .filter(|m| !j_string(m, "id").is_empty())
        .filter(|m| kilo_is_chat(m).unwrap_or(false))
        .collect();
    let free: Vec<Value> = live
        .iter()
        .filter(|m| kilo_is_free(m).unwrap_or(false))
        .cloned()
        .collect();
    let twins: Vec<String> = free
        .iter()
        .filter_map(|m| j_string(m, "id").strip_suffix(":free").map(str::to_string))
        .collect();
    let mut models: Vec<ModelDef> = Vec::new();
    for m in &free {
        let id = j_string(m, "id");
        if !id.ends_with(":free") && twins.iter().any(|t| t == id) {
            continue;
        }
        if let Ok(def) = kilo_model(m, None) {
            models.push(ModelDef::from_value(&def));
        }
    }
    for id in extra_ids {
        if models.iter().any(|m| &m.id == id) {
            continue;
        }
        if let Some(listed) = live.iter().find(|m| j_string(m, "id") == id) {
            let paid = !kilo_is_free(listed).unwrap_or(false);
            if let Ok(def) = kilo_model(listed, Some(paid)) {
                models.push(ModelDef::from_value(&def));
            }
        } else if id.ends_with(":free") || id.ends_with("/free") {
            let entry = Value::Object(vec![member("id", Value::from(id.as_str()))]);
            if let Ok(def) = kilo_model(&entry, None) {
                models.push(ModelDef::from_value(&def));
            }
        }
    }
    if models.is_empty() {
        return None;
    }
    Some(models)
}

/// Resolved Kilo lane configuration.
#[derive(Debug, Clone)]
pub struct KiloConfig {
    /// API key; empty means signed-out (`Bearer anonymous`).
    pub api_key: String,
    /// Extra model ids, deduped in insertion order.
    pub extra_ids: Vec<String>,
    /// Free-model pace in ms; `NaN`/non-positive disables pacing.
    pub pace_ms: f64,
}

impl KiloConfig {
    /// Resolve from explicit values + env values, as recorded:
    /// explicit key wins, then env; explicit models win, then the
    /// comma-separated env list; pace defaults 3000, unparsable env
    /// is `NaN` (pacing disabled).
    #[must_use]
    pub fn resolve(
        api_key: &str,
        models: &[String],
        env_api_key: Option<&str>,
        env_models: Option<&str>,
        env_pace_ms: Option<&str>,
    ) -> KiloConfig {
        let api_key = api_key.trim();
        let api_key = if api_key.is_empty() {
            env_api_key.unwrap_or_default().trim().to_string()
        } else {
            api_key.to_string()
        };
        let extra: Vec<String> = if models.is_empty() {
            env_models
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        } else {
            models.to_vec()
        };
        let mut extra_ids: Vec<String> = Vec::new();
        for id in extra {
            if !extra_ids.contains(&id) {
                extra_ids.push(id);
            }
        }
        let pace_ms = match env_pace_ms {
            None => 3000.0,
            Some(raw) => raw.trim().parse::<f64>().unwrap_or(f64::NAN),
        };
        KiloConfig {
            api_key,
            extra_ids,
            pace_ms,
        }
    }

    /// Resolve from our env names (`ROUTER_KILO_*`).
    #[must_use]
    pub fn from_env() -> KiloConfig {
        let get = |key: &str| std::env::var(key).ok();
        KiloConfig::resolve(
            "",
            &[],
            get("ROUTER_KILO_API_KEY").as_deref(),
            get("ROUTER_KILO_MODELS").as_deref(),
            get("ROUTER_KILO_FREE_PACE_MS").as_deref(),
        )
    }

    /// Request headers: signed-out sends `Bearer anonymous` (the
    /// gateway then rate-limits free models per IP).
    #[must_use]
    pub fn headers(&self) -> BTreeMap<String, String> {
        let key = if self.api_key.is_empty() {
            "anonymous"
        } else {
            &self.api_key
        };
        BTreeMap::from([
            ("authorization".to_string(), format!("Bearer {key}")),
            ("user-agent".to_string(), "bansos-router".to_string()),
        ])
    }
}

/// Free-model pacing state: starts of `:free`/`/free` models are
/// queued `pace_ms` apart (shared per-minute cap upstream). Paid and
/// non-free ids are not paced. The caller holds the pacer across the
/// wait, which is the queue.
#[derive(Debug)]
pub struct KiloPacer {
    pace_ms: f64,
    last_free_start_ms: Option<i64>,
}

impl KiloPacer {
    #[must_use]
    pub fn new(pace_ms: f64) -> KiloPacer {
        KiloPacer {
            pace_ms,
            last_free_start_ms: None,
        }
    }

    /// Milliseconds to wait before starting `model` at `now_ms`
    /// (0 = immediate), recording the start when the wait elapses:
    /// call [`KiloPacer::mark_start`] after sleeping.
    #[must_use]
    pub fn wait_ms(&self, model: &ModelDef, now_ms: i64) -> i64 {
        #[allow(clippy::neg_cmp_op_on_partial_ord)] // Go `!(paceMs > 0)`: NaN disables pacing
        if !(self.pace_ms > 0.0) || model.paid {
            return 0;
        }
        if !model.id.ends_with(":free") && !model.id.ends_with("/free") {
            return 0;
        }
        let Some(last) = self.last_free_start_ms else {
            return 0;
        };
        #[allow(clippy::cast_possible_truncation)] // Go time.Duration(paceMs)*ms truncates
        let pace = self.pace_ms as i64;
        last.saturating_add(pace).saturating_sub(now_ms).max(0)
    }

    /// Record a free-model start (only paced models move the clock).
    pub fn mark_start(&mut self, model: &ModelDef, now_ms: i64) {
        if self.pace_ms > 0.0
            && !model.paid
            && (model.id.ends_with(":free") || model.id.ends_with("/free"))
        {
            self.last_free_start_ms = Some(now_ms);
        }
    }
}

// ---- recording wrappers (evidence only) ----

fn parse_or_undefined(s: &str) -> Result<Value, String> {
    if s.is_empty() {
        return Ok(Value::Undefined);
    }
    Value::parse(s).map_err(|_| "invalid JSON input".to_string())
}

pub fn kilo_is_free_json(model_json: String) -> Result<bool, String> {
    kilo_is_free(&parse_or_undefined(&model_json)?)
}

pub fn kilo_is_chat_json(model_json: String) -> Result<bool, String> {
    kilo_is_chat(&parse_or_undefined(&model_json)?)
}

pub fn kilo_model_json(model_json: String, paid: String) -> Result<String, String> {
    let m = parse_or_undefined(&model_json)?;
    let paid = if paid.is_empty() {
        None
    } else {
        Some(paid == "true")
    };
    Ok(kilo_model(&m, paid)?.to_json_string())
}

pub fn kilo_catalog_json(status: i64, body: String, extra_json: String) -> Result<String, String> {
    let extra: Vec<String> = if extra_json.is_empty() {
        Vec::new()
    } else {
        match Value::parse(&extra_json) {
            Ok(Value::Array(items))
                if items
                    .iter()
                    .all(|item| matches!(item, Value::String(_) | Value::Null)) =>
            {
                items
                    .iter()
                    .map(|item| item.as_str().unwrap_or_default().to_string())
                    .collect()
            }
            _ => return Ok("null".to_string()),
        }
    };
    match kilo_classify_catalog(status, &body, &extra) {
        None => Ok("null".to_string()),
        Some(models) => {
            Ok(Value::Array(models.iter().map(ModelDef::to_value).collect()).to_json_string())
        }
    }
}

fn go_html_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Go encoding/json marshal of a map[string]any body: sorted keys,
/// HTML escaping, float64 numbers.
fn go_marshal_any(value: &Value) -> Option<String> {
    match value {
        Value::Null | Value::Undefined => Some("null".to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(_) => {
            let f = value.as_f64()?;
            if f.is_finite() {
                Some(format_go_float(f))
            } else {
                None
            }
        }
        Value::String(s) => Some(format!("\"{}\"", go_html_escape(s))),
        Value::Array(items) => {
            let parts: Option<Vec<String>> = items.iter().map(go_marshal_any).collect();
            Some(format!("[{}]", parts?.join(",")))
        }
        Value::Object(members) => {
            let mut dedup: Vec<(String, Value)> = Vec::new();
            for (k, v) in members {
                if let Some(slot) = dedup.iter_mut().find(|(key, _)| key == k) {
                    slot.1 = v.clone();
                } else {
                    dedup.push((k.clone(), v.clone()));
                }
            }
            dedup.sort_by(|a, b| a.0.cmp(&b.0));
            let mut parts = Vec::new();
            for (k, v) in &dedup {
                parts.push(format!("\"{}\":{}", go_html_escape(k), go_marshal_any(v)?));
            }
            Some(format!("{{{}}}", parts.join(",")))
        }
    }
}

pub fn kilo_config_json(
    api_key: String,
    models_json: String,
    env_json: String,
) -> Result<String, String> {
    // Go json.Unmarshal scaffolding semantics: null array elements
    // become "", non-string elements zero and parsing continues;
    // non-string env values land as present-but-empty.
    let models: Vec<String> = match Value::parse(&models_json) {
        Ok(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_string())
            .collect(),
        _ => Vec::new(),
    };
    let mut env: std::collections::BTreeMap<String, String> = Default::default();
    if let Ok(Value::Object(members)) = Value::parse(&env_json) {
        for (key, value) in members {
            env.insert(key, value.as_str().unwrap_or_default().to_string());
        }
    }
    let cfg = KiloConfig::resolve(
        &api_key,
        &models,
        env.get("KILO_API_KEY").map(String::as_str),
        env.get("KILO_MODELS").map(String::as_str),
        env.get("KILO_FREE_PACE_MS").map(String::as_str),
    );
    let pace = if cfg.pace_ms.is_nan() {
        "NaN".to_string()
    } else {
        format_float_g(cfg.pace_ms)
    };
    let headers = cfg.headers();
    let out = Value::Object(vec![
        (
            "authorization".to_string(),
            Value::from(headers["authorization"].as_str()),
        ),
        ("catalogURL".to_string(), Value::from(KILO_CATALOG_URL)),
        ("chatURL".to_string(), Value::from(KILO_CHAT_URL)),
        (
            "extraIDs".to_string(),
            Value::Array(
                cfg.extra_ids
                    .iter()
                    .map(|s| Value::from(s.as_str()))
                    .collect(),
            ),
        ),
        ("id".to_string(), Value::from("kilo")),
        ("kind".to_string(), Value::from("remote-keyless")),
        ("paceMs".to_string(), Value::from(pace.as_str())),
        ("relay".to_string(), Value::Bool(true)),
        ("responsesURL".to_string(), Value::from("")),
        (
            "userAgent".to_string(),
            Value::from(headers["user-agent"].as_str()),
        ),
    ]);
    Ok(go_marshal_any(&out).unwrap_or_else(|| "null".to_string()))
}

pub fn kilo_transform_json(body_json: String) -> Result<String, String> {
    let Ok(body) = Value::parse(&body_json) else {
        return Ok("null".to_string());
    };
    if !matches!(body, Value::Object(_) | Value::Null) {
        return Ok("null".to_string());
    }
    // Go map body: null body stays nil map, marshals as null.
    let body_str = if matches!(body, Value::Null) {
        "null".to_string()
    } else {
        match go_marshal_any(&body) {
            Some(s) => s,
            None => return Ok("null".to_string()),
        }
    };
    Ok(format!("{{\"body\":{body_str},\"retryNil\":true}}")) // recorded-literal: wrapper output shape
}

pub fn kilo_pace_json(
    pace_ms: String,
    paid: bool,
    id: String,
    elapsed_ms: i64,
    cancelled: bool,
) -> Result<String, String> {
    let pace: f64 = pace_ms.trim().parse().unwrap_or(f64::NAN);
    let model = ModelDef {
        id,
        paid,
        ..ModelDef::default()
    };
    let mut pacer = KiloPacer::new(pace);
    pacer.mark_start(&model, -elapsed_ms);
    let wait = pacer.wait_ms(&model, 0);
    if wait > 0 && cancelled {
        return Ok("ctx-error".to_string());
    }
    if wait >= 100 {
        return Ok("waited".to_string());
    }
    Ok("immediate".to_string())
}
