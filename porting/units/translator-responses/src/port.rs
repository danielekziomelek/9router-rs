//! Translator sub-unit A port (assembled from native
//! `router-translator::{json_string,value,responses}` plus the
//! recording wrappers below, which mirror
//! `translator_responses_record_export.go` normalization).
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

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

// ---------- jsonv-shaped helpers ----------

fn is_undef(value: &Value) -> bool {
    match value {
        Value::Undefined => true,
        Value::Object(members) => {
            members.len() == 1 && members[0].0 == "$undefined" && members[0].1 == Value::Bool(true)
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

// ---------- recording wrappers (mirror the Go scaffolding) ----------

fn resp_parse_or_undefined(s: &str) -> Result<Value, String> {
    if s.is_empty() {
        return Ok(Value::Undefined);
    }
    Value::parse(s).map_err(|_| "invalid JSON input".to_string())
}

fn resp_known_strings(value: &Value, known: &mut std::collections::BTreeSet<String>) {
    match value {
        Value::String(s) => {
            known.insert(s.clone());
        }
        Value::Array(items) => {
            for item in items {
                resp_known_strings(item, known);
            }
        }
        Value::Object(members) => {
            for (key, member) in members {
                known.insert(key.clone());
                resp_known_strings(member, known);
            }
        }
        _ => {}
    }
}

fn resp_minted_kind(s: &str) -> Option<&str> {
    let (kind, rest) = s.split_once('_')?;
    if !matches!(kind, "call" | "chatcmpl" | "msg" | "fc" | "resp") {
        return None;
    }
    if rest.is_empty()
        || !rest
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
    {
        return None;
    }
    Some(kind)
}

fn resp_normalize(out: &Value, known: &std::collections::BTreeSet<String>) -> Value {
    fn walk(
        value: &Value,
        known: &std::collections::BTreeSet<String>,
        placeholders: &mut std::collections::BTreeMap<String, String>,
        counts: &mut std::collections::BTreeMap<String, usize>,
        now_sec: i64,
    ) -> Value {
        match value {
            Value::String(s) => {
                if known.contains(s) {
                    return value.clone();
                }
                let Some(kind) = resp_minted_kind(s) else {
                    return value.clone();
                };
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
                    .map(|item| walk(item, known, placeholders, counts, now_sec))
                    .collect(),
            ),
            Value::Object(members) => Value::Object(
                members
                    .iter()
                    .map(|(key, member)| {
                        if (key == "created" || key == "created_at")
                            && let Value::Number(_) = member
                            && let Some(f) = member.as_f64()
                            && f > (now_sec - 86400) as f64
                            && f < (now_sec + 86400) as f64
                        {
                            return (key.clone(), Value::from(0_i64));
                        }
                        (
                            key.clone(),
                            walk(member, known, placeholders, counts, now_sec),
                        )
                    })
                    .collect(),
            ),
            _ => value.clone(),
        }
    }
    walk(
        out,
        known,
        &mut Default::default(),
        &mut Default::default(),
        now_milli() / 1000,
    )
}

fn resp_encode(out: &Value, inputs: &[&Value]) -> String {
    let mut known = std::collections::BTreeSet::new();
    for input in inputs {
        resp_known_strings(input, &mut known);
    }
    resp_normalize(out, &known).to_json_string()
}

pub fn resp_chat_to_responses_json(body_json: String, model: String) -> Result<String, String> {
    let body = resp_parse_or_undefined(&body_json)?;
    let out = chat_to_responses_body(&body, &model);
    Ok(resp_encode(&out, &[&body, &Value::from(model.as_str())]))
}

pub fn resp_responses_to_chat_json(resp_json: String, model: String) -> Result<String, String> {
    let resp = resp_parse_or_undefined(&resp_json)?;
    let out = responses_to_chat_json(&resp, &model);
    Ok(resp_encode(&out, &[&resp, &Value::from(model.as_str())]))
}

pub fn resp_to_chat_response_json(resp_json: String, model: String) -> Result<String, String> {
    let resp = resp_parse_or_undefined(&resp_json)?;
    let out = to_chat_response(&resp, &model);
    Ok(resp_encode(&out, &[&resp, &Value::from(model.as_str())]))
}

pub fn resp_render_response_json(chat_json: String, model: String) -> Result<String, String> {
    let chat = resp_parse_or_undefined(&chat_json)?;
    let out = render_response(&chat, &model);
    Ok(resp_encode(&out, &[&chat, &Value::from(model.as_str())]))
}

pub fn resp_extract_reasoning_json(message_json: String) -> Result<String, String> {
    let message = resp_parse_or_undefined(&message_json)?;
    Ok(extract_reasoning_text(&message))
}

pub fn resp_sanitize_chat_json(
    body_json: String,
    supports_developer_role: bool,
) -> Result<String, String> {
    let body = resp_parse_or_undefined(&body_json)?;
    let out = sanitize_chat_body(&body, supports_developer_role)?;
    Ok(resp_encode(&out, &[&body]))
}

pub fn resp_parse_chat_turn_json(body_json: String) -> Result<String, String> {
    let body = resp_parse_or_undefined(&body_json)?;
    let out = parse_chat_turn(&body);
    Ok(resp_encode(&out, &[&body]))
}

pub fn resp_parse_responses_turn_json(body_json: String) -> Result<String, String> {
    let body = resp_parse_or_undefined(&body_json)?;
    let out = parse_responses_turn(&body);
    Ok(resp_encode(&out, &[&body]))
}
