//! The Rust port of bansos-router-go `internal/server/ordered.go`,
//! recorded through the exported wrappers in
//! `ordered_record_export.go` (throwaway-copy scaffolding; the originals
//! are unexported and take `any`/`map[string]any`). See this crate's
//! README for how the recording source is recreated.
//!
//! The wrappers take JSON text, so this port carries a small parser with
//! Go `encoding/json` + `UseNumber` semantics: number literals survive
//! byte-exact, duplicate object keys keep the last value, lone
//! surrogates decode to U+FFFD, and invalid or trailing-garbage input
//! records as `""`. Nesting past 1000 levels is rejected here; Go's
//! decoder allows 10000 — a named gap, unreachable for Zen bodies and
//! for the recorded/generated inputs.

#![forbid(unsafe_code)]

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

/// The order Zen transforms append absent top-level keys.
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

fn hex_digit(n: u8) -> u8 {
    if n < 10 { b'0' + n } else { b'a' + n - 10 }
}

/// Unit 1 `AppendString`: `encoding/json` with `SetEscapeHTML(false)`.
/// `<`, `>` and `&` go out raw; the Zen gate fingerprints that.
fn append_json_string(dst: &mut Vec<u8>, s: &str) {
    append_json_string_inner(dst, s, false);
}

/// The `encoding/json.Marshal` fallback string form: HTML escaping on.
fn append_json_string_html(dst: &mut Vec<u8>, s: &str) {
    append_json_string_inner(dst, s, true);
}

fn append_json_string_inner(dst: &mut Vec<u8>, s: &str, escape_html: bool) {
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
            '<' if escape_html => dst.extend_from_slice(b"\\u003c"),
            '>' if escape_html => dst.extend_from_slice(b"\\u003e"),
            '&' if escape_html => dst.extend_from_slice(b"\\u0026"),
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

/// A parsed JSON value with `UseNumber` literals and map semantics
/// (duplicate keys: last wins).
enum Value {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

const MAX_DEPTH: usize = 1000;

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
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
        self.expect(b'"')?;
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
                                // High surrogate: pair with a following
                                // \uDC00-\uDFFF, else U+FFFD (Go).
                                let save = self.pos;
                                let paired = if self.bytes[self.pos..].starts_with(b"\\u") {
                                    self.pos += 2;
                                    match self.hex4() {
                                        Some(second) if (0xdc00..0xe000).contains(&second) => {
                                            let c = 0x10000
                                                + ((first - 0xd800) << 10)
                                                + (second - 0xdc00);
                                            char::from_u32(c)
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
                    // Copy one UTF-8 scalar; the input is a &str, so the
                    // bytes are always well-formed.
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
                let mut members: Vec<(String, Value)> = Vec::new();
                self.skip_ws();
                if self.expect(b'}').is_some() {
                    return Some(Value::Object(members));
                }
                loop {
                    self.skip_ws();
                    let key = self.string()?;
                    self.skip_ws();
                    self.expect(b':')?;
                    let val = self.value(depth + 1)?;
                    if let Some(slot) = members.iter_mut().find(|(k, _)| *k == key) {
                        slot.1 = val;
                    } else {
                        members.push((key, val));
                    }
                    self.skip_ws();
                    if self.expect(b',').is_some() {
                        continue;
                    }
                    self.expect(b'}')?;
                    return Some(Value::Object(members));
                }
            }
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                self.skip_ws();
                if self.expect(b']').is_some() {
                    return Some(Value::Array(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    self.skip_ws();
                    if self.expect(b',').is_some() {
                        continue;
                    }
                    self.expect(b']')?;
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

    /// Parse one value and require nothing but whitespace after it,
    /// matching the wrapper's trailing-garbage check.
    fn parse(text: &str) -> Option<Value> {
        let mut parser = Parser::new(text);
        let value = parser.value(0)?;
        parser.skip_ws();
        if parser.pos == parser.bytes.len() {
            Some(value)
        } else {
            None
        }
    }
}

fn append_ordered(dst: &mut Vec<u8>, value: &Value) {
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
    let mut keys: Vec<&str> = members.iter().map(|(k, _)| k.as_str()).collect();
    keys.sort_by(|a, b| compare_keys(a, b));
    dst.push(b'{');
    for (i, key) in keys.iter().enumerate() {
        if i > 0 {
            dst.push(b',');
        }
        append_json_string(dst, key);
        dst.push(b':');
        let val = &members.iter().find(|(k, _)| k == key).expect("key").1;
        append_ordered(dst, val);
    }
    dst.push(b'}');
}

fn ordered_marshal_with_order(members: &[(String, Value)], order: &[String]) -> Vec<u8> {
    let mut dst = Vec::with_capacity(4096);
    if order.is_empty() {
        append_ordered_object(&mut dst, members);
        return dst;
    }
    let mut keys: Vec<&str> = Vec::new();
    for key in order {
        if members.iter().any(|(k, _)| k == key) && !keys.contains(&key.as_str()) {
            keys.push(key.as_str());
        }
    }
    for key in APPENDED_KEY_ORDER {
        if members.iter().any(|(k, _)| k == key) && !keys.contains(&key) {
            keys.push(key);
        }
    }
    let mut rest: Vec<&str> = members
        .iter()
        .map(|(k, _)| k.as_str())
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
        let val = &members.iter().find(|(k, _)| k == key).expect("key").1;
        append_ordered(&mut dst, val);
    }
    dst.push(b'}');
    dst
}

fn to_string(bytes: Vec<u8>) -> String {
    // The writer only emits valid UTF-8: keys/strings come from &str
    // input and number literals are ASCII.
    String::from_utf8(bytes).unwrap_or_default()
}

/// Port of `OrderedMarshalJSON` (`internal/server/ordered_record_export.go:32`):
/// `orderedMarshalWithOrder` over a `UseNumber`-parsed body. A `null`
/// body is a nil map and marshals as `{}`; anything unparseable or not
/// an object records as `""`.
pub fn ordered_marshal_json(body_json: String, order: Vec<String>) -> Result<String, String> {
    match Parser::parse(&body_json) {
        Some(Value::Object(members)) => Ok(to_string(ordered_marshal_with_order(&members, &order))),
        Some(Value::Null) => Ok("{}".to_string()),
        _ => Ok(String::new()),
    }
}

/// Port of `OrderedMarshalValueJSON` (`internal/server/ordered_record_export.go:42`):
/// `orderedMarshal`, priority sort at every level.
pub fn ordered_marshal_value_json(value_json: String) -> Result<String, String> {
    match Parser::parse(&value_json) {
        Some(value) => {
            let mut dst = Vec::with_capacity(4096);
            append_ordered(&mut dst, &value);
            Ok(to_string(dst))
        }
        None => Ok(String::new()),
    }
}

/// Port of `OrderedBodyKeyOrder` (`internal/server/ordered_record_export.go:53`):
/// `withBodyKeyOrder`'s derivation — first-seen dedupe, then
/// `stream_options` last when streaming and absent.
pub fn ordered_body_key_order(keys: Vec<String>, stream: bool) -> Result<Vec<String>, String> {
    let mut order: Vec<String> = Vec::new();
    for key in keys {
        if !order.contains(&key) {
            order.push(key);
        }
    }
    if stream && !order.iter().any(|k| k == "stream_options") {
        order.push("stream_options".to_string());
    }
    Ok(order)
}

/// Go `encoding/json` float64 formatting: shortest digits, decimal form
/// for `1e-6 <= |x| < 1e21`, exponent form outside it (`1e+21`, `1e-7`).
/// NaN and infinities fail to marshal in Go, and `appendOrdered` turns
/// that error into `null`.
///
/// The digits come from serde_json's Ryu formatting, not Rust's
/// `Display`: both are shortest round-trip, but they break last-digit
/// ties differently, and Go's strconv follows Ryu (fuzz seed 466017366:
/// -937684554068452.2 in Go/Ryu, .3 in Rust Display).
fn format_go_float(x: f64) -> String {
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
        // Decimal form: place the point exponent+1 digits in.
        let point = exponent + 1;
        if point <= 0 {
            out.push_str("0.");
            for _ in 0..-point {
                out.push('0');
            }
            out.push_str(&digits);
        } else if (point as usize) >= digits.len() {
            out.push_str(&digits);
            for _ in 0..(point as usize - digits.len()) {
                out.push('0');
            }
        } else {
            out.push_str(&digits[..point as usize]);
            out.push('.');
            out.push_str(&digits[point as usize..]);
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

/// Port of `OrderedMarshalFloat64` (`internal/server/ordered_record_export.go:69`):
/// `appendOrdered`'s float64 fallback through `encoding/json`.
pub fn ordered_marshal_float64(x: f64) -> Result<String, String> {
    Ok(format_go_float(x))
}

/// Port of `OrderedMarshalInt64` (`internal/server/ordered_record_export.go:74`).
pub fn ordered_marshal_int64(x: i64) -> Result<String, String> {
    Ok(x.to_string())
}

/// Port of `OrderedMarshalStringSlice` (`internal/server/ordered_record_export.go:80`):
/// typed-slice fallback through `encoding/json` (HTML escaping on). A
/// nil slice marshals as `null` in Go but cannot cross this bridge as
/// `Vec<String>`; that distinction is a named gap.
pub fn ordered_marshal_string_slice(xs: Vec<String>) -> Result<String, String> {
    let mut dst = Vec::new();
    dst.push(b'[');
    for (i, s) in xs.iter().enumerate() {
        if i > 0 {
            dst.push(b',');
        }
        append_json_string_html(&mut dst, s);
    }
    dst.push(b']');
    Ok(to_string(dst))
}

/// Port of `OrderedMarshalStringMap` (`internal/server/ordered_record_export.go:86`):
/// typed-map fallback through `encoding/json` — alphabetical keys, HTML
/// escaping on; a nil map (`null` across the bridge) is `null`.
pub fn ordered_marshal_string_map(m: serde_json::Value) -> Result<String, String> {
    match m {
        serde_json::Value::Null => Ok("null".to_string()),
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(&String, &str)> = Vec::with_capacity(map.len());
            for (key, value) in &map {
                match value.as_str() {
                    Some(s) => entries.push((key, s)),
                    None => return Err("map value is not a string".to_string()),
                }
            }
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let mut dst = Vec::new();
            dst.push(b'{');
            for (i, (key, value)) in entries.iter().enumerate() {
                if i > 0 {
                    dst.push(b',');
                }
                append_json_string_html(&mut dst, key);
                dst.push(b':');
                append_json_string_html(&mut dst, value);
            }
            dst.push(b'}');
            Ok(to_string(dst))
        }
        _ => Err("argument is not a map".to_string()),
    }
}
