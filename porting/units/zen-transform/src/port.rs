//! The Rust port of bansos-router-go Zen request transforms
//! (`internal/upstreams/clients.go` transform half plus the
//! tool-bridge pieces of `internal/protocols`), recorded through the
//! exported wrappers in `zen_transform_record_export.go`
//! (throwaway-copy scaffolding). See this crate's README for how the
//! recording source is recreated.
//!
//! The transforms mirror the native landing
//! (`router-providers::zen_transform` over `router-translator::value`);
//! this crate is the standalone evidence copy.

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

// --- recording wrapper entry points ---

fn invalid() -> String {
    "invalid JSON input".to_string()
}

fn parse_body(body_json: &str) -> Result<Value, String> {
    let value = Value::parse(body_json).map_err(|_| invalid())?;
    if !matches!(value, Value::Object(_)) {
        return Err(invalid());
    }
    normalize_go_body(&value).ok_or_else(invalid)
}

/// Port of `ZenTransformJSON`.
pub fn zen_transform_json(body_json: String, wire_api: String) -> Result<String, String> {
    let body = parse_body(&body_json)?;
    Ok(go_marshal(&transform_request_body(&body, &wire_api)))
}

/// Port of `ZenRetryShapeJSON`.
pub fn zen_retry_shape_json(body_json: String, wire_api: String) -> Result<String, String> {
    let body = parse_body(&body_json)?;
    match retry_shape(&body, &wire_api) {
        Some(out) => Ok(go_marshal(&out)),
        None => Ok("null".to_string()),
    }
}

/// Port of `ZenFingerprintToolsJSON`.
pub fn zen_fingerprint_tools_json(shape: String) -> Result<String, String> {
    Ok(go_marshal(&Value::Array(fingerprint_tools(&shape))))
}

/// Port of `ZenMcpAliasJSON`.
pub fn zen_mcp_alias_json(name: String) -> Result<String, String> {
    Ok(mcp_alias(&name))
}

/// Port of `ZenMcpAliasOriginJSON`.
pub fn zen_mcp_alias_origin_json(alias: String) -> Result<String, String> {
    match mcp_alias_origin(&alias) {
        Some(origin) => Ok(go_marshal(&Value::from(origin))),
        None => Ok("null".to_string()),
    }
}

/// Port of `ZenRestoreBridgedCallsJSON`.
pub fn zen_restore_bridged_calls_json(
    messages_json: String,
    tools_json: String,
) -> Result<String, String> {
    let messages = Value::parse(&messages_json).map_err(|_| invalid())?;
    let tools = Value::parse(&tools_json).map_err(|_| invalid())?;
    Ok(restore_bridged_calls(&messages, &tools).to_json_string())
}
