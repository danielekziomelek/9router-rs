//! The Rust port of bansos-router-go Zen identity/headers
//! (`internal/upstreams/clients.go`), recorded through the exported
//! wrappers in `zen_identity_record_export.go` (throwaway-copy
//! scaffolding with injected state and minted-value normalization).
//! See this crate's README for how the recording source is recreated.
//!
//! The identity store, header shaping and value model mirror the
//! native landing (`router-providers::zen_identity`,
//! `router-translator::value`); this crate is the standalone evidence
//! copy. Minted values come from the deterministic random source and
//! are normalized to the same placeholders the recording used.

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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Env pin for the opencode user agent.
pub const OPENCODE_UA_ENV: &str = "ROUTER_OPENCODE_UA";
/// Env kill switch: `off` disables identity rotation.
pub const ZEN_ROTATION_ENV: &str = "ROUTER_ZEN_ROTATION";

const OPENCODE_UA_FALLBACK: &str = "latest/2.1.3/cli";
const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const IDENTITY_CACHE_TTL_MS: i64 = 30_000;

/// UA pool indexed by `rotation_count % len`.
const ZEN_UA_POOL: [&str; 3] = [
    "opencode/latest/2.1.3/cli",
    "opencode/latest/2.6.4/cli",
    "opencode/local/2.6.4/cli",
];

const PASSTHROUGH_HEADERS: [&str; 9] = [
    "user-agent",
    "x-opencode-client",
    "x-opencode-project",
    "x-opencode-session",
    "x-opencode-session-id",
    "x-opencode-parent-session-id",
    "x-session-affinity",
    "x-session-id",
    "x-parent-session-id",
];

/// One Zen session identity, persisted as `zen-identity.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ZenIdentity {
    pub session: String,
    pub project: String,
    pub parent: String,
    pub rotated: bool,
    pub supersedes: String,
}

impl ZenIdentity {
    /// Serialize as the identity file: Go `json.MarshalIndent`
    /// (2-space, field order, `omitempty`, HTML escaping).
    #[must_use]
    pub fn to_file_json(&self) -> String {
        fn esc(s: &str) -> String {
            // Go encoding/json string with HTML escaping on.
            Value::from(s)
                .to_json_string()
                .replace('<', "\\u003c")
                .replace('>', "\\u003e")
                .replace('&', "\\u0026")
        }
        let mut lines = vec![
            format!("  \"session\": {}", esc(&self.session)),
            format!("  \"project\": {}", esc(&self.project)),
        ];
        if !self.parent.is_empty() {
            lines.push(format!("  \"parent\": {}", esc(&self.parent)));
        }
        if self.rotated {
            lines.push("  \"rotated\": true".to_string());
        }
        if !self.supersedes.is_empty() {
            lines.push(format!("  \"supersedes\": {}", esc(&self.supersedes)));
        }
        format!("{{\n{}\n}}", lines.join(",\n"))
    }

    /// Parse the identity file with Go `json.Unmarshal` semantics:
    /// case-insensitive keys, last duplicate wins, `null` leaves the
    /// zero value, unknown fields ignored, type mismatch fails.
    #[must_use]
    pub fn from_file_json(text: &str) -> Option<ZenIdentity> {
        let value = Value::parse(text).ok()?;
        let Value::Object(members) = value else {
            return None;
        };
        let mut identity = ZenIdentity::default();
        for (key, val) in &members {
            let field = key.to_ascii_lowercase();
            match field.as_str() {
                "session" | "project" | "parent" | "supersedes" => {
                    let slot = match field.as_str() {
                        "session" => &mut identity.session,
                        "project" => &mut identity.project,
                        "parent" => &mut identity.parent,
                        _ => &mut identity.supersedes,
                    };
                    match val {
                        Value::String(s) => slot.clone_from(s),
                        Value::Null => {}
                        _ => return None,
                    }
                }
                "rotated" => match val {
                    Value::Bool(b) => identity.rotated = *b,
                    Value::Null => {}
                    _ => return None,
                },
                _ => {}
            }
        }
        Some(identity)
    }
}

/// The opencode UA under an env pin: `opencode/<pin>`, pin already
/// prefixed kept, empty pin is the fallback.
#[must_use]
pub fn open_code_ua(ua_env: &str) -> String {
    let pin = ua_env.trim();
    if pin.is_empty() {
        return format!("opencode/{OPENCODE_UA_FALLBACK}");
    }
    if pin.starts_with("opencode/") {
        pin.to_string()
    } else {
        format!("opencode/{pin}")
    }
}

/// UA for a rotation count: env pin wins over the pool.
///
/// # Errors
/// The recorded Go panic text for a negative count (pool index).
pub fn zen_ua_for_count(count: i64, ua_env: &str) -> Result<String, String> {
    if !ua_env.trim().is_empty() {
        return Ok(open_code_ua(ua_env));
    }
    let index = count % i64::try_from(ZEN_UA_POOL.len()).unwrap_or(3);
    usize::try_from(index)
        .ok()
        .and_then(|i| ZEN_UA_POOL.get(i))
        .map(|ua| (*ua).to_string())
        .ok_or_else(|| format!("runtime error: index out of range [{index}]"))
}

/// Rotation kill switch: only `off` (trimmed, case-insensitive).
#[must_use]
pub fn zen_rotation_disabled(rotation_env: &str) -> bool {
    rotation_env.trim().eq_ignore_ascii_case("off")
}

/// 48-bit value as 12 lowercase hex digits, descending-layout time
/// component of session/request ids.
#[must_use]
pub fn time_hex_from(value: u64) -> String {
    let masked = value & ((1u64 << 48) - 1);
    let mut out = String::with_capacity(12);
    for i in 0..6 {
        let byte = (masked >> (40 - 8 * i)) & 0xff;
        {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
        }
    }
    out
}

/// 14 random bytes as base62 (byte % 62), the id suffix.
#[must_use]
pub fn unstable_random(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|c| BASE62[usize::from(*c) % 62] as char)
        .collect()
}

/// Session id layout: `ses_` + inverted time hex + base62 suffix, so
/// ids sort descending by creation time.
#[must_use]
pub fn session_id_at(ts_millis: i64, counter: i64, random: &[u8]) -> String {
    let current = ts_millis
        .cast_unsigned()
        .wrapping_mul(0x1000)
        .wrapping_add(counter.cast_unsigned());
    format!("ses_{}{}", time_hex_from(!current), unstable_random(random))
}

/// Request id layout: `msg_` + time hex + base62 suffix.
#[must_use]
pub fn request_id_at(ts_millis: i64, random: &[u8]) -> String {
    let current = ts_millis
        .cast_unsigned()
        .wrapping_mul(0x1000)
        .wrapping_add(1);
    format!("msg_{}{}", time_hex_from(current), unstable_random(random))
}

/// Go `http.CanonicalHeaderKey`: first and post-dash letters upper,
/// rest lower; invalid field bytes leave the key unchanged.
#[must_use]
pub fn canonical_header_key(key: &str) -> String {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic() && b != b':') {
        return key.to_string();
    }
    let mut out = String::with_capacity(key.len());
    let mut upper = true;
    for ch in key.chars() {
        if upper {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push(ch.to_ascii_lowercase());
        }
        upper = ch == '-';
    }
    out
}

/// `http.Header.Get`: canonical-key lookup, first value, `""` absent.
#[must_use]
pub fn header_get<'a>(headers: &'a BTreeMap<String, Vec<String>>, name: &str) -> &'a str {
    headers
        .get(&canonical_header_key(name))
        .and_then(|values| values.first())
        .map_or("", String::as_str)
}

/// Lowercase every key; a key already lowercase wins over a
/// canonical-case duplicate, as recorded.
#[must_use]
pub fn lower_header_clone(prev: &BTreeMap<String, Vec<String>>) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (key, values) in prev {
        let lower = key.to_lowercase();
        if lower == *key {
            out.insert(lower, values.clone());
        } else {
            out.entry(lower).or_insert_with(|| values.clone());
        }
    }
    out
}

/// One SQLite cell for identity row selection.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SqliteCell {
    /// `"null"` | `"int"` | `"float"` | `"text"` | `"blob"`.
    pub kind: String,
    pub int: i64,
    pub float: f64,
    pub text: String,
}

/// Rank a `time_updated`/`time_created` cell: numeric by value, text
/// (ISO timestamps) lexicographically after numeric zeroes.
#[must_use]
#[allow(clippy::cast_precision_loss)] // Go float64(cell.Int), exact semantics
pub fn sqlite_order_key(cell: &SqliteCell) -> (f64, String) {
    match cell.kind.as_str() {
        "int" => (cell.int as f64, String::new()),
        "float" => (cell.float, String::new()),
        "text" => match cell.text.parse::<f64>() {
            Ok(n) => (n, String::new()),
            Err(_) => (0.0, cell.text.clone()),
        },
        _ => (0.0, String::new()),
    }
}

/// Pick the newest identity from `session_v2` rows, falling back to
/// legacy `session` rows.
#[must_use]
pub fn pick_local_identity(
    session_v2: &[BTreeMap<String, SqliteCell>],
    session: &[BTreeMap<String, SqliteCell>],
) -> Option<ZenIdentity> {
    for (rows, order_by) in [(session_v2, "time_updated"), (session, "time_created")] {
        let mut best: Option<ZenIdentity> = None;
        let mut best_key = 0.0f64;
        let mut best_text = String::new();
        for row in rows {
            let (Some(id), Some(project)) = (row.get("id"), row.get("project_id")) else {
                continue;
            };
            if id.kind != "text"
                || project.kind != "text"
                || id.text.is_empty()
                || project.text.is_empty()
            {
                continue;
            }
            let (key, text) = row
                .get(order_by)
                .map_or((0.0, String::new()), sqlite_order_key);
            if best.is_none()
                || key > best_key
                || (key.total_cmp(&best_key).is_eq() && text > best_text)
            {
                best = Some(ZenIdentity {
                    session: id.text.clone(),
                    project: project.text.clone(),
                    ..ZenIdentity::default()
                });
                best_key = key;
                best_text = text;
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

fn go_filepath_join(parts: &[&str]) -> String {
    // filepath.Join on unix: join with /, then Clean.
    let joined = parts
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        return ".".to_string();
    }
    let absolute = joined.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if stack.last().is_some_and(|last| *last != "..") {
                    stack.pop();
                } else if !absolute {
                    stack.push("..");
                }
            }
            _ => stack.push(part),
        }
    }
    let cleaned = stack.join("/");
    if absolute {
        format!("/{cleaned}")
    } else if cleaned.is_empty() {
        ".".to_string()
    } else {
        cleaned
    }
}

/// Local OpenCode DB candidate paths, in probe order.
#[must_use]
pub fn identity_candidates(home: &str, local_app_data: &str) -> Vec<String> {
    let mut candidates = vec![
        go_filepath_join(&[home, ".local", "share", "opencode", "opencode.db"]),
        go_filepath_join(&[
            home,
            "Library",
            "Application Support",
            "opencode",
            "opencode.db",
        ]),
    ];
    if !local_app_data.is_empty() {
        candidates.push(go_filepath_join(&[
            local_app_data,
            "opencode",
            "opencode.db",
        ]));
    }
    candidates
}

/// Where minted randomness comes from. `Deterministic` exists for
/// tests and the recording port; production uses the OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RandomSource {
    Os,
    Deterministic(u64),
}

/// Stateful Zen identity: cache, burned session, rotation count, and
/// the identity file under `dir`.
#[derive(Debug, Clone)]
pub struct ZenIdentityStore {
    pub dir: PathBuf,
    pub cached: Option<ZenIdentity>,
    /// Last identity check, unix millis (injected clock).
    pub last_check_ms: i64,
    pub rotation_count: i64,
    pub burned: String,
    pub ua_env: String,
    pub rotation_env: String,
    /// Newest local OpenCode DB identity, injected until the SQLite
    /// reader unit lands.
    pub local_identity: Option<ZenIdentity>,
    pub random: RandomSource,
    last_session_ts: i64,
    session_counter: i64,
    deterministic_counter: u64,
}

impl ZenIdentityStore {
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            cached: None,
            last_check_ms: i64::MIN / 2,
            rotation_count: 0,
            burned: String::new(),
            ua_env: std::env::var(OPENCODE_UA_ENV).unwrap_or_default(),
            rotation_env: std::env::var(ZEN_ROTATION_ENV).unwrap_or_default(),
            local_identity: None,
            random: RandomSource::Os,
            last_session_ts: 0,
            session_counter: 0,
            deterministic_counter: 0,
        }
    }

    fn identity_file(&self) -> PathBuf {
        self.dir.join("zen-identity.json")
    }

    fn random_bytes(&mut self, n: usize) -> Vec<u8> {
        match self.random {
            RandomSource::Deterministic(seed) => {
                self.deterministic_counter += 1;
                let base = seed.wrapping_add(self.deterministic_counter.wrapping_mul(0x9e37_79b9));
                (0..n)
                    .map(|i| {
                        let mixed = base
                            .wrapping_add((i as u64).wrapping_mul(0x2545_f491))
                            .rotate_left(23);
                        u8::try_from((mixed >> 32) & 0xff).unwrap_or(0)
                    })
                    .collect()
            }
            RandomSource::Os => {
                let mut buf = vec![0u8; n];
                if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
                    use std::io::Read as _;
                    if file.read_exact(&mut buf).is_ok() {
                        return buf;
                    }
                }
                // Fallback: time/pid xorshift. Identity ids only need
                // uniqueness shape, not cryptographic strength.
                let mut state = now_ms().cast_unsigned()
                    ^ (u64::from(std::process::id()) << 32)
                    ^ 0x2545_f491_4f6c_dd1d;
                for byte in &mut buf {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    *byte = u8::try_from((state >> 32) & 0xff).unwrap_or(0);
                }
                buf
            }
        }
    }

    fn random_hex(&mut self, n: usize) -> String {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(n * 2);
        for b in self.random_bytes(n) {
            let _ = write!(out, "{b:02x}");
        }
        out
    }

    fn generate_session_id(&mut self, now: i64) -> String {
        if now != self.last_session_ts {
            self.last_session_ts = now;
            self.session_counter = 0;
        }
        self.session_counter += 1;
        let random = self.random_bytes(14);
        session_id_at(now, self.session_counter, &random)
    }

    fn generate_request_id(&mut self, now: i64) -> String {
        let random = self.random_bytes(14);
        request_id_at(now, &random)
    }

    fn hydrate_burned(&mut self, identity: &ZenIdentity) {
        if !identity.supersedes.is_empty() {
            self.burned.clone_from(&identity.supersedes);
        }
    }

    fn save(&mut self, identity: &ZenIdentity, now: i64) {
        let unchanged = self.cached.as_ref() == Some(identity);
        self.cached = Some(identity.clone());
        self.last_check_ms = now;
        self.hydrate_burned(identity);
        if unchanged {
            return;
        }
        let _ = std::fs::create_dir_all(&self.dir);
        let _ = std::fs::write(self.identity_file(), identity.to_file_json());
    }

    fn read_identity_file(&self) -> Option<ZenIdentity> {
        let text = std::fs::read_to_string(self.identity_file()).ok()?;
        let parsed = ZenIdentity::from_file_json(&text)?;
        if parsed.session.is_empty() || parsed.project.is_empty() {
            return None;
        }
        Some(parsed)
    }

    /// Load the current identity: 30s cache, then a rotated identity
    /// file (adopting a genuinely new local DB session over it), then
    /// the local DB, then the plain identity file, then a synthetic
    /// fallback saved for next time.
    pub fn load(&mut self, now: i64) -> ZenIdentity {
        if let Some(cached) = self.cached.clone()
            && now - self.last_check_ms < IDENTITY_CACHE_TTL_MS
        {
            self.hydrate_burned(&cached);
            return cached;
        }
        self.last_check_ms = now;

        if let Some(parsed) = self.read_identity_file()
            && parsed.rotated
        {
            if let Some(local) = self.local_identity.clone()
                && local.session != parsed.supersedes
            {
                self.hydrate_burned(&parsed);
                let mut local = local;
                local.rotated = false;
                local.supersedes = String::new();
                self.save(&local, now);
                self.hydrate_burned(&parsed);
                return local;
            }
            self.cached = Some(parsed.clone());
            self.hydrate_burned(&parsed);
            return parsed;
        }

        if let Some(local) = self.local_identity.clone() {
            self.hydrate_burned(&local);
            self.save(&local, now);
            return local;
        }
        if let Some(parsed) = self.read_identity_file() {
            self.cached = Some(parsed.clone());
            self.hydrate_burned(&parsed);
            return parsed;
        }
        let fallback = ZenIdentity {
            session: self.generate_session_id(now),
            project: self.random_hex(20),
            ..ZenIdentity::default()
        };
        self.save(&fallback, now);
        fallback
    }

    fn mint_rotated(&mut self, burned: &str, now: i64) -> ZenIdentity {
        self.rotation_count += 1;
        let session = self.generate_session_id(now);
        let mut parent = self.generate_session_id(now);
        while parent == session {
            parent = self.generate_session_id(now);
        }
        let identity = ZenIdentity {
            session,
            project: self.random_hex(20),
            parent,
            rotated: true,
            supersedes: burned.to_string(),
        };
        self.burned = burned.to_string();
        self.save(&identity, now);
        identity
    }

    /// TLS fingerprint variant for the current rotation count.
    #[must_use]
    pub fn fingerprint_variant(&self) -> i64 {
        self.rotation_count % 4
    }

    /// Shape opencode headers for one attempt: passthrough identity,
    /// burned-session discard, UA precedence (env pin > rotated pool >
    /// caller > fallback), trace headers, optional request id.
    ///
    /// # Errors
    /// The recorded Go panic text when a rotated identity meets a
    /// negative rotation count (pool index).
    #[allow(clippy::too_many_lines)] // one recorded header-shaping pass
    pub fn opencode_headers(
        &mut self,
        caller: Option<&BTreeMap<String, Vec<String>>>,
        with_request_header: bool,
        now: i64,
    ) -> Result<BTreeMap<String, String>, String> {
        let mut headers: BTreeMap<String, String> = BTreeMap::new();
        if let Some(caller) = caller {
            for name in PASSTHROUGH_HEADERS {
                let value = header_get(caller, name);
                if value.is_empty() {
                    continue;
                }
                if name == "user-agent" {
                    if value.starts_with("opencode/") {
                        headers.insert("User-Agent".to_string(), value.to_string());
                    }
                } else {
                    headers.insert(name.to_string(), value.to_string());
                }
            }
        }

        let mut identity = self.load(now);
        let burned = self.burned.clone();
        let caller_session = headers
            .get("x-opencode-session")
            .cloned()
            .unwrap_or_default();
        let caller_burned = !burned.is_empty() && caller_session == burned;
        let identity_burned = !burned.is_empty() && identity.session == burned;
        if identity_burned
            && (caller_burned || caller_session.is_empty())
            && !zen_rotation_disabled(&self.rotation_env)
        {
            identity = self.load(now);
            if identity.session == burned {
                identity = self.mint_rotated(&burned, now);
            }
        }
        if caller_burned {
            for name in [
                "x-opencode-session",
                "x-opencode-session-id",
                "x-opencode-parent-session-id",
                "x-session-affinity",
                "x-session-id",
                "x-parent-session-id",
                "x-opencode-project",
            ] {
                headers.remove(name);
            }
        } else if headers
            .get("x-opencode-session")
            .is_some_and(|v| !v.is_empty())
            && headers
                .get("x-opencode-project")
                .is_some_and(|v| !v.is_empty())
        {
            self.save(
                &ZenIdentity {
                    session: headers["x-opencode-session"].clone(),
                    project: headers["x-opencode-project"].clone(),
                    parent: headers
                        .get("x-opencode-parent-session-id")
                        .cloned()
                        .unwrap_or_default(),
                    ..ZenIdentity::default()
                },
                now,
            );
        }

        let trace_id = self.random_hex(16);
        let span_id = self.random_hex(8);
        let parent_span_id = self.random_hex(8);
        let session = headers
            .get("x-opencode-session")
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| identity.session.clone());
        let project = headers
            .get("x-opencode-project")
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| identity.project.clone());
        let parent = headers
            .get("x-opencode-parent-session-id")
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| identity.parent.clone());

        if !self.ua_env.trim().is_empty() {
            headers.insert("User-Agent".to_string(), open_code_ua(&self.ua_env));
        } else if identity.rotated {
            headers.insert(
                "User-Agent".to_string(),
                zen_ua_for_count(self.rotation_count, &self.ua_env)?,
            );
        } else if !headers.contains_key("User-Agent") {
            headers.insert("User-Agent".to_string(), open_code_ua(&self.ua_env));
        }
        headers
            .entry("authorization".to_string())
            .or_insert_with(|| "Bearer public".to_string());
        headers
            .entry("x-opencode-client".to_string())
            .or_insert_with(|| "cli".to_string());
        headers.insert("x-opencode-project".to_string(), project);
        headers.insert("x-opencode-session".to_string(), session.clone());
        headers
            .entry("x-opencode-session-id".to_string())
            .or_insert_with(|| session.clone());
        if !parent.is_empty() {
            headers.insert("x-opencode-parent-session-id".to_string(), parent.clone());
        }
        let affinity = if parent.is_empty() { session } else { parent };
        headers.insert("x-session-affinity".to_string(), affinity);
        headers
            .entry("b3".to_string())
            .or_insert_with(|| format!("{trace_id}-{span_id}-1-{parent_span_id}"));
        headers
            .entry("traceparent".to_string())
            .or_insert_with(|| format!("00-{trace_id}-{span_id}-01"));
        if with_request_header {
            let request = self.generate_request_id(now);
            headers.insert("x-opencode-request".to_string(), request);
        }
        Ok(headers)
    }

    /// Burn the current identity and mint a fresh one, returning the
    /// complete replacement header set (lowercase keys) plus the TLS
    /// variant. Disabled rotation returns a lowercase clone unchanged.
    ///
    /// # Errors
    /// The recorded Go panic text when the rotation count is negative
    /// enough to index the UA pool below zero.
    pub fn rotate(
        &mut self,
        prev: &BTreeMap<String, Vec<String>>,
        now: i64,
    ) -> Result<(BTreeMap<String, Vec<String>>, i64), String> {
        if zen_rotation_disabled(&self.rotation_env) {
            return Ok((lower_header_clone(prev), self.fingerprint_variant()));
        }
        let current = self.load(now);
        let burned = current.session.clone();
        self.burned.clone_from(&burned);
        let identity = self.mint_rotated(&burned, now);
        let count = self.rotation_count;
        let variant = count % 4;
        let ua = zen_ua_for_count(count, &self.ua_env)?;

        let mut out = lower_header_clone(prev);
        for name in [
            "x-opencode-session",
            "x-opencode-session-id",
            "x-opencode-parent-session-id",
            "x-session-affinity",
            "x-session-id",
            "x-parent-session-id",
            "x-opencode-project",
            "user-agent",
            "b3",
            "traceparent",
            "x-opencode-request",
        ] {
            out.remove(name);
        }
        let trace_id = self.random_hex(16);
        let span_id = self.random_hex(8);
        let parent_span_id = self.random_hex(8);
        out.insert(
            "x-opencode-session-id".to_string(),
            vec![identity.session.clone()],
        );
        out.insert(
            "x-opencode-session".to_string(),
            vec![identity.session.clone()],
        );
        out.insert(
            "x-opencode-parent-session-id".to_string(),
            vec![identity.parent.clone()],
        );
        out.insert(
            "x-session-affinity".to_string(),
            vec![identity.parent.clone()],
        );
        out.insert("x-session-id".to_string(), vec![identity.session.clone()]);
        out.insert("x-opencode-project".to_string(), vec![identity.project]);
        out.insert("user-agent".to_string(), vec![ua]);
        out.insert(
            "b3".to_string(),
            vec![format!("{trace_id}-{span_id}-1-{parent_span_id}")],
        );
        out.insert(
            "traceparent".to_string(),
            vec![format!("00-{trace_id}-{span_id}-01")],
        );
        let request = self.generate_request_id(now);
        out.insert("x-opencode-request".to_string(), vec![request]);
        out.entry("x-opencode-client".to_string())
            .or_insert_with(|| vec!["cli".to_string()]);
        out.entry("authorization".to_string())
            .or_insert_with(|| vec!["Bearer public".to_string()]);
        Ok((out, variant))
    }
}

/// Current unix time in millis.
#[must_use]
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Identity file path under a data dir.
#[must_use]
pub fn identity_file_in(dir: &Path) -> PathBuf {
    dir.join("zen-identity.json")
}

// --- recording wrapper entry points ---

use std::collections::BTreeMap as PortMap;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

const PORT_NOW_MS: i64 = 1_767_225_600_000;
static PORT_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

fn invalid() -> String {
    "invalid JSON input".to_string()
}

// Go encoding/json output value: sorted object keys, HTML escaping,
// encoding/json float formatting.
#[derive(Clone)]
enum JVal {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<JVal>),
    Object(Vec<(String, JVal)>),
    /// Go struct marshal: declaration order, not sorted.
    Struct(Vec<(String, JVal)>),
}

fn go_json_escape(s: &str) -> String {
    Value::from(s)
        .to_json_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
}

fn go_marshal(value: &JVal) -> String {
    match value {
        JVal::Null => "null".to_string(),
        JVal::Bool(true) => "true".to_string(),
        JVal::Bool(false) => "false".to_string(),
        JVal::Int(n) => n.to_string(),
        JVal::Float(f) => {
            if f.is_finite() {
                format_go_float(*f)
            } else {
                "null".to_string()
            }
        }
        JVal::Str(s) => go_json_escape(s),
        JVal::Array(items) => {
            let parts: Vec<String> = items.iter().map(go_marshal).collect();
            format!("[{}]", parts.join(","))
        }
        JVal::Struct(members) => {
            let parts: Vec<String> = members
                .iter()
                .map(|(k, v)| format!("{}:{}", go_json_escape(k), go_marshal(v)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        JVal::Object(members) => {
            let mut sorted = members.clone();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            let parts: Vec<String> = sorted
                .iter()
                .map(|(k, v)| format!("{}:{}", go_json_escape(k), go_marshal(v)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

fn identity_jval(identity: &ZenIdentity) -> JVal {
    identity_jval_ordered(identity, false)
}

fn identity_jval_ordered(identity: &ZenIdentity, struct_order: bool) -> JVal {
    let mut members = vec![
        ("session".to_string(), JVal::Str(identity.session.clone())),
        ("project".to_string(), JVal::Str(identity.project.clone())),
    ];
    if !identity.parent.is_empty() {
        members.push(("parent".to_string(), JVal::Str(identity.parent.clone())));
    }
    if identity.rotated {
        members.push(("rotated".to_string(), JVal::Bool(true)));
    }
    if !identity.supersedes.is_empty() {
        members.push((
            "supersedes".to_string(),
            JVal::Str(identity.supersedes.clone()),
        ));
    }
    if struct_order {
        JVal::Struct(members)
    } else {
        JVal::Object(members)
    }
}

// Args parsing with Go encoding/json struct semantics: case-insensitive
// keys, last duplicate wins, null leaves the zero value, type mismatch
// is the scaffolding error.
fn parse_args(text: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str(text).map_err(|_| invalid())
}

fn field<'a>(obj: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    let members = obj.as_object()?;
    members
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
}

fn str_field(obj: &serde_json::Value, name: &str) -> Result<String, String> {
    match field(obj, name) {
        None | Some(serde_json::Value::Null) => Ok(String::new()),
        Some(serde_json::Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(invalid()),
    }
}

fn bool_field(obj: &serde_json::Value, name: &str) -> Result<bool, String> {
    match field(obj, name) {
        None | Some(serde_json::Value::Null) => Ok(false),
        Some(serde_json::Value::Bool(b)) => Ok(*b),
        Some(_) => Err(invalid()),
    }
}

fn int_field(obj: &serde_json::Value, name: &str) -> Result<i64, String> {
    match field(obj, name) {
        None | Some(serde_json::Value::Null) => Ok(0),
        Some(v) => v.as_i64().ok_or_else(invalid),
    }
}

fn identity_from_json_value(v: &serde_json::Value) -> Result<Option<ZenIdentity>, String> {
    match v {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Object(_) => Ok(Some(ZenIdentity {
            session: str_field(v, "session")?,
            project: str_field(v, "project")?,
            parent: str_field(v, "parent")?,
            rotated: bool_field(v, "rotated")?,
            supersedes: str_field(v, "supersedes")?,
        })),
        _ => Err(invalid()),
    }
}

struct PortState {
    store: ZenIdentityStore,
    dir: std::path::PathBuf,
}

fn setup_state(state: &serde_json::Value) -> Result<PortState, String> {
    if !state.is_object() && !state.is_null() {
        return Err(invalid());
    }
    let counter = PORT_DIR_COUNTER.fetch_add(1, AtomicOrdering::SeqCst);
    let dir = std::env::temp_dir().join(format!("zenid-port-{}-{counter}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|_| invalid())?;

    let file = match field(state, "file") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(invalid()),
    };
    if let Some(content) = file {
        std::fs::write(dir.join("zen-identity.json"), content).map_err(|_| invalid())?;
    }
    let local_db = str_field(state, "localDB")?;
    let cached = match field(state, "cached") {
        None => None,
        Some(v) => identity_from_json_value(v)?,
    };
    let cache_age_ms = int_field(state, "cacheAgeMs")?;

    let mut store = ZenIdentityStore::new(dir.clone());
    store.ua_env = str_field(state, "uaEnv")?;
    store.rotation_env = str_field(state, "rotationEnv")?;
    store.burned = str_field(state, "burned")?;
    store.rotation_count = int_field(state, "rotationCount")?;
    store.random = RandomSource::Deterministic(0x5eed);
    store.local_identity = match local_db.as_str() {
        "both" => Some(ZenIdentity {
            session: "ses_new".to_string(),
            project: "proj_new".to_string(),
            ..ZenIdentity::default()
        }),
        "legacy" => Some(ZenIdentity {
            session: "ses_b".to_string(),
            project: "proj_b".to_string(),
            ..ZenIdentity::default()
        }),
        "" => None,
        _ => Some(ZenIdentity {
            session: "ses_new".to_string(),
            project: "proj_new".to_string(),
            ..ZenIdentity::default()
        }),
    };
    if cached.is_some() {
        // Go: lastIdentityCheck = now - cacheAgeMs*time.Millisecond,
        // with int64 duration overflow wrapping. Only freshness is
        // observable, so map the wrapped age to fresh/stale.
        let age_ns = cache_age_ms.wrapping_mul(1_000_000);
        store.last_check_ms = if age_ns < 30_000_000_000 {
            PORT_NOW_MS
        } else {
            PORT_NOW_MS - 60_000
        };
    }
    store.cached = cached;
    Ok(PortState { store, dir })
}

fn state_after(port: &PortState) -> JVal {
    let file =
        std::fs::read_to_string(port.dir.join("zen-identity.json")).map_or(JVal::Null, JVal::Str);
    JVal::Object(vec![
        ("burned".to_string(), JVal::Str(port.store.burned.clone())),
        (
            "cached".to_string(),
            port.store.cached.as_ref().map_or(JVal::Null, identity_jval),
        ),
        ("file".to_string(), file),
        (
            "rotationCount".to_string(),
            JVal::Int(port.store.rotation_count),
        ),
    ])
}

fn headers_map(
    value: Option<&serde_json::Value>,
) -> Result<Option<PortMap<String, Vec<String>>>, String> {
    match value {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Object(members)) => {
            let mut out = PortMap::new();
            for (key, val) in members {
                let values = match val {
                    serde_json::Value::Null => Vec::new(),
                    serde_json::Value::Array(items) => {
                        let mut values = Vec::new();
                        for item in items {
                            match item {
                                serde_json::Value::String(s) => values.push(s.clone()),
                                serde_json::Value::Null => values.push(String::new()),
                                _ => return Err(invalid()),
                            }
                        }
                        values
                    }
                    _ => return Err(invalid()),
                };
                out.insert(key.clone(), values);
            }
            Ok(Some(out))
        }
        Some(_) => Err(invalid()),
    }
}

fn known_strings(args_json: &str) -> std::collections::BTreeSet<String> {
    fn walk(v: &serde_json::Value, known: &mut std::collections::BTreeSet<String>) {
        match v {
            serde_json::Value::String(s) => {
                known.insert(s.clone());
                for part in s.split('-') {
                    known.insert(part.to_string());
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    walk(item, known);
                }
            }
            serde_json::Value::Object(members) => {
                for val in members.values() {
                    walk(val, known);
                }
            }
            _ => {}
        }
    }
    let mut known = std::collections::BTreeSet::new();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(args_json) {
        walk(&v, &mut known);
    }
    known
}

fn is_hex(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn normalize_minted(out: JVal, known: &std::collections::BTreeSet<String>) -> JVal {
    struct Normalizer<'a> {
        known: &'a std::collections::BTreeSet<String>,
        placeholders: PortMap<String, String>,
        counts: PortMap<&'static str, usize>,
    }
    impl Normalizer<'_> {
        fn placeholder(&mut self, kind: &'static str, value: &str) -> String {
            if let Some(p) = self.placeholders.get(value) {
                return p.clone();
            }
            let count = self.counts.entry(kind).or_insert(0);
            *count += 1;
            let p = if kind == "ses" || kind == "msg" {
                format!("{kind}_<minted{count}>")
            } else {
                format!("<{kind}{count}>")
            };
            self.placeholders.insert(value.to_string(), p.clone());
            p
        }

        fn replace_ids(&mut self, s: &str, prefix: &'static str) -> String {
            let mut out = String::new();
            let mut rest = s;
            while let Some(at) = rest.find(prefix) {
                out.push_str(&rest[..at]);
                let candidate = &rest[at..];
                let tail = &candidate[prefix.len()..];
                let matched = tail.len() >= 26
                    && is_hex(&tail[..12])
                    && tail[12..26].bytes().all(|b| b.is_ascii_alphanumeric());
                if matched {
                    let id = &candidate[..prefix.len() + 26];
                    if self.known.contains(id) {
                        out.push_str(id);
                    } else {
                        out.push_str(&self.placeholder(prefix.trim_end_matches('_'), id));
                    }
                    rest = &candidate[prefix.len() + 26..];
                } else {
                    out.push_str(prefix);
                    rest = &candidate[prefix.len()..];
                }
            }
            out.push_str(rest);
            out
        }

        fn replace_hex_words(&mut self, s: &str) -> String {
            let mut out = String::new();
            let mut word = String::new();
            let flush = |word: &mut String, out: &mut String, norm: &mut Self| {
                if [40usize, 32, 16].contains(&word.len())
                    && is_hex(word)
                    && !norm.known.contains(word.as_str())
                {
                    let kind = match word.len() {
                        40 => "project",
                        32 => "trace",
                        _ => "span",
                    };
                    let p = norm.placeholder(kind, &word.clone());
                    out.push_str(&p);
                } else {
                    out.push_str(word);
                }
                word.clear();
            };
            for ch in s.chars() {
                if ch.is_ascii_alphanumeric() || ch == '_' {
                    word.push(ch);
                } else {
                    flush(&mut word, &mut out, self);
                    out.push(ch);
                }
            }
            flush(&mut word, &mut out, self);
            out
        }

        fn walk(&mut self, value: JVal) -> JVal {
            match value {
                JVal::Str(s) => {
                    let s = self.replace_ids(&s, "ses_");
                    let s = self.replace_ids(&s, "msg_");
                    let s = self.replace_hex_words(&s);
                    let parts: Vec<String> = s
                        .split('-')
                        .map(|part| {
                            if [40usize, 32, 16].contains(&part.len())
                                && is_hex(part)
                                && !self.known.contains(part)
                            {
                                let kind = match part.len() {
                                    40 => "project",
                                    32 => "trace",
                                    _ => "span",
                                };
                                self.placeholder(kind, part)
                            } else {
                                part.to_string()
                            }
                        })
                        .collect();
                    JVal::Str(parts.join("-"))
                }
                JVal::Array(items) => {
                    JVal::Array(items.into_iter().map(|item| self.walk(item)).collect())
                }
                JVal::Struct(members) => JVal::Struct(
                    members
                        .into_iter()
                        .map(|(k, v)| {
                            let v = self.walk(v);
                            (k, v)
                        })
                        .collect(),
                ),
                JVal::Object(members) => {
                    let mut sorted = members;
                    sorted.sort_by(|a, b| a.0.cmp(&b.0));
                    JVal::Object(
                        sorted
                            .into_iter()
                            .map(|(k, v)| {
                                let v = self.walk(v);
                                (k, v)
                            })
                            .collect(),
                    )
                }
                other => other,
            }
        }
    }
    Normalizer {
        known,
        placeholders: PortMap::new(),
        counts: PortMap::new(),
    }
    .walk(out)
}

fn marshal_normalized(out: JVal, args_json: &str) -> String {
    go_marshal(&normalize_minted(out, &known_strings(args_json)))
}

/// Port of `ZenUAJSON`.
pub fn zen_uajson(ua_env: String, count: i64) -> Result<String, String> {
    Ok(format!(
        "{}\n{}",
        open_code_ua(&ua_env),
        zen_ua_for_count(count, &ua_env)?
    ))
}

/// Port of `ZenRotationDisabledJSON`.
pub fn zen_rotation_disabled_json(rotation_env: String) -> Result<bool, String> {
    Ok(zen_rotation_disabled(&rotation_env))
}

/// Port of `ZenTimeHexJSON`.
pub fn zen_time_hex_json(value: String) -> Result<String, String> {
    let digits = value.strip_prefix('+').unwrap_or(&value);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let n: u64 = digits.parse().map_err(|_| invalid())?;
    Ok(time_hex_from(n))
}

fn decode_random(hex_bytes: &str) -> Result<Vec<u8>, String> {
    if hex_bytes.len() != 28 {
        return Err(invalid());
    }
    let mut out = Vec::new();
    let bytes = hex_bytes.as_bytes();
    for pair in bytes.chunks(2) {
        let text = std::str::from_utf8(pair).map_err(|_| invalid())?;
        out.push(u8::from_str_radix(text, 16).map_err(|_| invalid())?);
    }
    Ok(out)
}

/// Port of `ZenSessionIDJSON`.
pub fn zen_session_idjson(
    ts_millis: i64,
    counter: i64,
    random_hex_bytes: String,
) -> Result<String, String> {
    Ok(session_id_at(
        ts_millis,
        counter,
        &decode_random(&random_hex_bytes)?,
    ))
}

/// Port of `ZenRequestIDJSON`.
pub fn zen_request_idjson(ts_millis: i64, random_hex_bytes: String) -> Result<String, String> {
    Ok(request_id_at(ts_millis, &decode_random(&random_hex_bytes)?))
}

/// Port of `ZenIdentityFileJSON`.
pub fn zen_identity_file_json(identity_json: String) -> Result<String, String> {
    let value = Value::parse(&identity_json).map_err(|_| invalid())?;
    let identity = match value {
        Value::Null => ZenIdentity::default(),
        _ => ZenIdentity::from_file_json(&identity_json).ok_or_else(invalid)?,
    };
    Ok(identity.to_file_json())
}

/// Port of `ZenLoadIdentityJSON`.
pub fn zen_load_identity_json(args_json: String) -> Result<String, String> {
    let args = parse_args(&args_json)?;
    let mut port = setup_state(&args)?;
    let identity = port.store.load(PORT_NOW_MS);
    let out = JVal::Object(vec![
        ("identity".to_string(), identity_jval(&identity)),
        ("state".to_string(), state_after(&port)),
    ]);
    let _ = std::fs::remove_dir_all(&port.dir);
    Ok(marshal_normalized(out, &args_json))
}

/// Port of `ZenOpencodeHeadersJSON`.
pub fn zen_opencode_headers_json(args_json: String) -> Result<String, String> {
    let args = parse_args(&args_json)?;
    if !args.is_object() && !args.is_null() {
        return Err(invalid());
    }
    let state = field(&args, "state")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let mut port = setup_state(&state)?;
    let caller = headers_map(field(&args, "caller"))?;
    let with_request = bool_field(&args, "withRequestHeader")?;
    let headers = port
        .store
        .opencode_headers(caller.as_ref(), with_request, PORT_NOW_MS)?;
    let headers_jval = JVal::Object(
        headers
            .into_iter()
            .map(|(k, v)| (k, JVal::Str(v)))
            .collect(),
    );
    let out = JVal::Object(vec![
        ("headers".to_string(), headers_jval),
        ("state".to_string(), state_after(&port)),
    ]);
    let _ = std::fs::remove_dir_all(&port.dir);
    Ok(marshal_normalized(out, &args_json))
}

/// Port of `ZenRotateJSON`.
pub fn zen_rotate_json(args_json: String) -> Result<String, String> {
    let args = parse_args(&args_json)?;
    if !args.is_object() && !args.is_null() {
        return Err(invalid());
    }
    let state = field(&args, "state")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let mut port = setup_state(&state)?;
    let prev = headers_map(field(&args, "prev"))?.unwrap_or_default();
    let (headers, variant) = port.store.rotate(&prev, PORT_NOW_MS)?;
    let headers_jval = JVal::Object(
        headers
            .into_iter()
            .map(|(k, vs)| (k, JVal::Array(vs.into_iter().map(JVal::Str).collect())))
            .collect(),
    );
    let out = JVal::Object(vec![
        ("headers".to_string(), headers_jval),
        ("state".to_string(), state_after(&port)),
        ("variant".to_string(), JVal::Int(variant)),
    ]);
    let _ = std::fs::remove_dir_all(&port.dir);
    Ok(marshal_normalized(out, &args_json))
}

/// Port of `ZenLowerHeaderCloneJSON`.
pub fn zen_lower_header_clone_json(headers_json: String) -> Result<String, String> {
    let args = parse_args(&headers_json)?;
    let headers = headers_map(Some(&args))?.unwrap_or_default();
    let cloned = lower_header_clone(&headers);
    Ok(go_marshal(&JVal::Object(
        cloned
            .into_iter()
            .map(|(k, vs)| (k, JVal::Array(vs.into_iter().map(JVal::Str).collect())))
            .collect(),
    )))
}

fn cell_from_json(v: &serde_json::Value) -> Result<SqliteCell, String> {
    if v.is_null() {
        return Ok(SqliteCell::default());
    }
    if !v.is_object() {
        return Err(invalid());
    }
    let float = match field(v, "float") {
        None | Some(serde_json::Value::Null) => 0.0,
        Some(n) => n.as_f64().ok_or_else(invalid)?,
    };
    Ok(SqliteCell {
        kind: str_field(v, "kind")?,
        int: int_field(v, "int")?,
        float,
        text: str_field(v, "text")?,
    })
}

/// Port of `ZenSQLiteOrderKeyJSON`.
pub fn zen_sq_lite_order_key_json(cell_json: String) -> Result<String, String> {
    let args = parse_args(&cell_json)?;
    let cell = cell_from_json(&args)?;
    let (key, text) = sqlite_order_key(&cell);
    Ok(go_marshal(&JVal::Array(vec![
        JVal::Float(key),
        JVal::Str(text),
    ])))
}

fn rows_from_json(
    value: Option<&serde_json::Value>,
) -> Result<Vec<PortMap<String, SqliteCell>>, String> {
    match value {
        None | Some(serde_json::Value::Null) => Ok(Vec::new()),
        Some(serde_json::Value::Array(rows)) => {
            let mut out = Vec::new();
            for row in rows {
                if row.is_null() {
                    out.push(PortMap::new());
                    continue;
                }
                let members = row.as_object().ok_or_else(invalid)?;
                let mut cells = PortMap::new();
                for (key, cell) in members {
                    cells.insert(key.clone(), cell_from_json(cell)?);
                }
                out.push(cells);
            }
            Ok(out)
        }
        Some(_) => Err(invalid()),
    }
}

/// Port of `ZenQueryRowsJSON`.
pub fn zen_query_rows_json(args_json: String) -> Result<String, String> {
    let args = parse_args(&args_json)?;
    if !args.is_object() && !args.is_null() {
        return Err(invalid());
    }
    let session_v2 = rows_from_json(field(&args, "sessionV2"))?;
    let session = rows_from_json(field(&args, "session"))?;
    match pick_local_identity(&session_v2, &session) {
        Some(identity) => Ok(go_marshal(&identity_jval_ordered(&identity, true))),
        None => Ok("null".to_string()),
    }
}

/// Port of `ZenIdentityCandidatesJSON`.
pub fn zen_identity_candidates_json(
    home: String,
    local_app_data: String,
) -> Result<String, String> {
    Ok(go_marshal(&JVal::Array(
        identity_candidates(&home, &local_app_data)
            .into_iter()
            .map(JVal::Str)
            .collect(),
    )))
}
