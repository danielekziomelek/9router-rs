//! The Rust port of bansos-router-go Zen catalog classification
//! (`internal/upstreams`: `ZenEntryIsFree`, `ZenModelFromIndex`, the
//! `zenSeeds` table, `zenListingModalities`, `zenEntryToIndex`, and
//! `FetchCatalog`'s pure filter loop), recorded through the exported
//! wrappers in `zen_catalog_record_export.go` (throwaway-copy
//! scaffolding; the originals take `jsonv.Value`). See this crate's
//! README for how the recording source is recreated.
//!
//! The value model, JS semantics helpers and catalog logic mirror the
//! native landing (`router-translator::value`,
//! `router-providers::zen_catalog`); this crate is the standalone
//! evidence copy rust-anything replays the recording against. An empty
//! JSON-text parameter is `undefined`; unparseable JSON is the
//! scaffolding error `invalid JSON input`, except in classify, where
//! it mirrors the unreachable/malformed result `null`.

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

// --- recording wrapper entry points ---

fn parse_or_undefined(text: &str) -> Result<Value, String> {
    if text.is_empty() {
        return Ok(Value::Undefined);
    }
    Value::parse(text).map_err(|_| "invalid JSON input".to_string())
}

/// Port of `ZenEntryIsFreeJSON` (`internal/upstreams/zen_catalog_record_export.go:33`).
pub fn zen_entry_is_free_json(entry_json: String, indexed_json: String) -> Result<bool, String> {
    let entry = parse_or_undefined(&entry_json)?;
    let indexed = parse_or_undefined(&indexed_json)?;
    zen_entry_is_free(&entry, &indexed)
}

/// Port of `ZenModelFromIndexJSON` (`internal/upstreams/zen_catalog_record_export.go:47`).
pub fn zen_model_from_index_json(id: String, model_json: String) -> Result<String, String> {
    let model = parse_or_undefined(&model_json)?;
    Ok(zen_model_from_index(&id, &model)?.to_json_string())
}

/// Port of `ZenEntryToIndexJSON` (`internal/upstreams/zen_catalog_record_export.go:61`).
pub fn zen_entry_to_index_json(entry_json: String, indexed_json: String) -> Result<String, String> {
    let entry = parse_or_undefined(&entry_json)?;
    let indexed = parse_or_undefined(&indexed_json)?;
    Ok(zen_entry_to_index(&entry, &indexed).to_json_string())
}

/// Port of `ZenListingModalitiesJSON` (`internal/upstreams/zen_catalog_record_export.go:74`).
pub fn zen_listing_modalities_json(entry_json: String) -> Result<String, String> {
    let entry = parse_or_undefined(&entry_json)?;
    let items: Vec<Value> = zen_listing_modalities(&entry)
        .iter()
        .map(|s| Value::from(s.as_str()))
        .collect();
    Ok(Value::Array(items).to_json_string())
}

/// Port of `ZenSeedModelsJSON` (`internal/upstreams/zen_catalog_record_export.go:88`).
pub fn zen_seed_models_json() -> Result<String, String> {
    let items: Vec<Value> = zen_seed_models().iter().map(ModelDef::to_value).collect();
    Ok(Value::Array(items).to_json_string())
}

/// Port of `ZenClassifyCatalogJSON` (`internal/upstreams/zen_catalog_record_export.go:103`).
pub fn zen_classify_catalog_json(
    listing_json: String,
    index_json: String,
) -> Result<String, String> {
    let Ok(listing) = Value::parse(&listing_json) else {
        return Ok("null".to_string());
    };
    let indexed = if index_json.is_empty() {
        Value::Undefined
    } else {
        match Value::parse(&index_json) {
            Ok(v) => v,
            Err(_) => return Ok("null".to_string()),
        }
    };
    match zen_classify_catalog(&listing, &indexed) {
        Some(models) => {
            let items: Vec<Value> = models.iter().map(ModelDef::to_value).collect();
            Ok(Value::Array(items).to_json_string())
        }
        None => Ok("null".to_string()),
    }
}
