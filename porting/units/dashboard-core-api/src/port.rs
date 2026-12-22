//! Rust port of the dashboard-core-api recording wrappers: the
//! pure dashboard read behaviors of 9router-go (settings and
//! connection sanitizers, provider catalog constants, combo
//! strategy resolution, providers/client helpers, suggested-model
//! filters, empty read shapes) over `serde_json::Value`, state
//! JSON in / canonical JSON out identical to the Go wrappers in
//! `core_record_export.go`.
//!
//! Canonical form mirrors the wrapper: object keys sorted at
//! every depth and every number float64-rounded (the wrapper
//! round-trips through `map[string]any`), while struct-shaped
//! results also carry their exact raw marshal (declaration field
//! order, `encoding/json/v2` omitempty semantics: empty strings,
//! nil pointers and empty slices/maps are omitted, false/0
//! scalars are not).

#![forbid(unsafe_code)]

use serde_json::{Map, Number, Value};

use crate::catalog_data::{
    CATEGORY_ORDER, CHAT_REGISTRY_IDS, NO_AUTH_REGISTRY_IDS, NO_AUTH_TOTAL, PROVIDER_ALIASES,
    REGISTRY_ALIASES, REGISTRY_IDS, RESERVED_PREFIXES,
};

const BAD_STATE: &str = "{\"error\":\"bad state\"}";

// ---------------------------------------------------------------------
// Go encoding/json/v2 parsing (the subset state JSON can reach):
// duplicate object keys are an error, lone surrogates are an
// error, numbers that overflow float64 are an error, integer
// literals keep their exact value for int-field validation.
// ---------------------------------------------------------------------

struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
}

fn parse_state(state: &str) -> Option<Value> {
    let mut p = Parser {
        bytes: state.as_bytes(),
        at: 0,
    };
    let value = p.value(0)?;
    p.ws();
    if p.at != p.bytes.len() {
        return None;
    }
    Some(value)
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.at < self.bytes.len()
            && matches!(self.bytes[self.at], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.at += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > 2000 {
            return None;
        }
        self.ws();
        match self.peek()? {
            b'{' => self.object(depth),
            b'[' => self.array(depth),
            b'"' => Some(Value::String(self.string()?)),
            b't' => self.literal("true", Value::Bool(true)),
            b'f' => self.literal("false", Value::Bool(false)),
            b'n' => self.literal("null", Value::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }

    fn literal(&mut self, text: &str, value: Value) -> Option<Value> {
        if self.bytes[self.at..].starts_with(text.as_bytes()) {
            self.at += text.len();
            Some(value)
        } else {
            None
        }
    }

    fn object(&mut self, depth: usize) -> Option<Value> {
        self.at += 1;
        let mut map = Map::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Some(Value::Object(map));
        }
        loop {
            self.ws();
            if self.peek() != Some(b'"') {
                return None;
            }
            let key = self.string()?;
            if map.contains_key(&key) {
                return None; // json/v2 rejects duplicate member names
            }
            self.ws();
            if self.peek() != Some(b':') {
                return None;
            }
            self.at += 1;
            let value = self.value(depth + 1)?;
            map.insert(key, value);
            self.ws();
            match self.peek()? {
                b',' => self.at += 1,
                b'}' => {
                    self.at += 1;
                    return Some(Value::Object(map));
                }
                _ => return None,
            }
        }
    }

    fn array(&mut self, depth: usize) -> Option<Value> {
        self.at += 1;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.at += 1;
            return Some(Value::Array(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            self.ws();
            match self.peek()? {
                b',' => self.at += 1,
                b']' => {
                    self.at += 1;
                    return Some(Value::Array(items));
                }
                _ => return None,
            }
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let mut n: u32 = 0;
        for _ in 0..4 {
            let b = self.peek()?;
            self.at += 1;
            n = n * 16
                + match b {
                    b'0'..=b'9' => u32::from(b - b'0'),
                    b'a'..=b'f' => u32::from(b - b'a') + 10,
                    b'A'..=b'F' => u32::from(b - b'A') + 10,
                    _ => return None,
                };
        }
        Some(n)
    }

    fn string(&mut self) -> Option<String> {
        self.at += 1; // opening quote
        let mut out = String::new();
        loop {
            let b = self.peek()?;
            match b {
                b'"' => {
                    self.at += 1;
                    return Some(out);
                }
                b'\\' => {
                    self.at += 1;
                    let esc = self.peek()?;
                    self.at += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            if (0xd800..0xdc00).contains(&first) {
                                if self.peek() != Some(b'\\') {
                                    return None;
                                }
                                self.at += 1;
                                if self.peek() != Some(b'u') {
                                    return None;
                                }
                                self.at += 1;
                                let second = self.hex4()?;
                                if !(0xdc00..0xe000).contains(&second) {
                                    return None;
                                }
                                let c = 0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00);
                                out.push(char::from_u32(c)?);
                            } else if (0xdc00..0xe000).contains(&first) {
                                return None;
                            } else {
                                out.push(char::from_u32(first)?);
                            }
                        }
                        _ => return None,
                    }
                }
                0x00..=0x1f => return None,
                _ => {
                    let rest = std::str::from_utf8(&self.bytes[self.at..]).ok()?;
                    let c = rest.chars().next()?;
                    out.push(c);
                    self.at += c.len_utf8();
                }
            }
        }
    }

    fn number(&mut self) -> Option<Value> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        match self.peek()? {
            b'0' => self.at += 1,
            b'1'..=b'9' => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.at += 1;
                }
            }
            _ => return None,
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.at += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return None;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.at += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return None;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.at += 1;
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.at]).ok()?;
        if !is_float {
            if let Ok(n) = text.parse::<i64>() {
                return Some(Value::Number(n.into()));
            }
            if let Ok(n) = text.parse::<u64>() {
                return Some(Value::Number(n.into()));
            }
        }
        let f: f64 = text.parse().ok()?;
        if f.is_infinite() {
            return None; // json/v2: number out of range for float64
        }
        Number::from_f64(f).map(Value::Number)
    }
}

// ---------------------------------------------------------------------
// Go encoding/json/v2 marshaling.
// ---------------------------------------------------------------------

fn go_json_float(value: f64) -> String {
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0".to_string()
        } else {
            "0".to_string()
        };
    }
    let abs = value.abs();
    if !(1e-6..1e21).contains(&abs) {
        let text = format!("{value:e}");
        let (mantissa, exponent) = text.split_once('e').unwrap_or((text.as_str(), "0"));
        let exponent: i32 = exponent.parse().unwrap_or(0);
        return format!("{mantissa}e{exponent:+}");
    }
    format!("{value}")
}

fn write_go_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Serialize exactly as json/v2 marshals the corresponding Go
/// value: object keys in map insertion order (callers insert
/// struct fields in declaration order, map keys pre-sorted),
/// integers exact, floats in Go form.
fn go_marshal(value: &Value) -> String {
    let mut out = String::new();
    write_go_value(&mut out, value);
    out
}

fn write_go_value(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else if let Some(f) = n.as_f64() {
                out.push_str(&go_json_float(f));
            }
        }
        Value::String(s) => write_go_string(out, s),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_go_value(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_go_string(out, k);
                out.push(':');
                write_go_value(out, v);
            }
            out.push('}');
        }
    }
}

/// The wrapper's canonical form: keys sorted at every depth,
/// every number float64-rounded (round-trip through `any`).
fn canonical(value: &Value) -> String {
    go_marshal(&canonical_value(value))
}

fn canonical_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                out.insert(key.clone(), canonical_value(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_value).collect()),
        Value::Number(n) => n
            .as_f64()
            .and_then(Number::from_f64)
            .map_or(Value::Null, Value::Number),
        other => other.clone(),
    }
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    let mut map = Map::new();
    for (k, v) in pairs {
        map.insert(k.to_string(), v);
    }
    Value::Object(map)
}

fn s(text: &str) -> Value {
    Value::String(text.to_string())
}

fn num(n: i64) -> Value {
    Value::Number(n.into())
}

// ---------------------------------------------------------------------
// Go struct-field extraction with json/v2 unmarshal semantics.
// `None` means the state is bad (type error); JSON null / a
// missing key read as the zero value (or nil for pointer, slice
// and map fields, reported through the *_opt forms).
// ---------------------------------------------------------------------

fn as_object(value: &Value) -> Option<Option<&Map<String, Value>>> {
    match value {
        Value::Null => Some(None),
        Value::Object(map) => Some(Some(map)),
        _ => None,
    }
}

fn field<'a>(map: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Value> {
    map.and_then(|m| m.get(key))
}

fn get_string(map: Option<&Map<String, Value>>, key: &str) -> Option<String> {
    match field(map, key) {
        None | Some(Value::Null) => Some(String::new()),
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => None,
    }
}

fn get_string_opt(map: Option<&Map<String, Value>>, key: &str) -> Option<Option<String>> {
    match field(map, key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        Some(_) => None,
    }
}

fn get_int(map: Option<&Map<String, Value>>, key: &str) -> Option<i64> {
    match field(map, key) {
        None | Some(Value::Null) => Some(0),
        // json/v2 into Go int: integer literal syntax only, in range.
        Some(v) => v.as_i64(),
    }
}

fn get_int_opt(map: Option<&Map<String, Value>>, key: &str) -> Option<Option<i64>> {
    match field(map, key) {
        None | Some(Value::Null) => Some(None),
        Some(v) => v.as_i64().map(Some),
    }
}

fn get_bool(map: Option<&Map<String, Value>>, key: &str) -> Option<bool> {
    match field(map, key) {
        None | Some(Value::Null) => Some(false),
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => None,
    }
}

fn get_string_slice(map: Option<&Map<String, Value>>, key: &str) -> Option<Option<Vec<String>>> {
    match field(map, key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::Null => out.push(String::new()),
                    Value::String(text) => out.push(text.clone()),
                    _ => return None,
                }
            }
            Some(Some(out))
        }
        Some(_) => None,
    }
}

// ---------------------------------------------------------------------
// Go string helpers.
// ---------------------------------------------------------------------

fn go_trim_space(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace())
}

fn go_lower(text: &str) -> String {
    // strings.ToLower: simple per-rune mapping (U+0130 -> i,
    // Sigma -> sigma even word-finally).
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '\u{130}' {
            out.push('i');
        } else {
            let mut lowered = c.to_lowercase();
            match (lowered.next(), lowered.next()) {
                (Some(one), None) => out.push(one),
                _ => out.push(c),
            }
        }
    }
    out
}

fn go_upper(text: &str) -> String {
    // strings.ToUpper: simple per-rune mapping (no expansions).
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let mut upper = c.to_uppercase();
        match (upper.next(), upper.next()) {
            (Some(one), None) => out.push(one),
            _ => out.push(c),
        }
    }
    out
}

fn rune_count(text: &str) -> usize {
    text.chars().count()
}

fn rune_prefix(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

fn rune_suffix(text: &str, n: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start = chars.len().saturating_sub(n);
    chars[start..].iter().collect()
}

// ---------------------------------------------------------------------
// RFC3339 parsing (time.Parse(time.RFC3339 / RFC3339Nano)).
// Returns (unix seconds, nanoseconds).
// ---------------------------------------------------------------------

fn parse_rfc3339(text: &str) -> Option<(i64, u32)> {
    let b = text.as_bytes();
    if b.len() < 20 {
        return None;
    }
    let digits = |from: usize, len: usize| -> Option<i64> {
        let mut n: i64 = 0;
        for i in from..from + len {
            let d = *b.get(i)?;
            if !d.is_ascii_digit() {
                return None;
            }
            n = n * 10 + i64::from(d - b'0');
        }
        Some(n)
    };
    let year = digits(0, 4)?;
    if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let month = digits(5, 2)?;
    let day = digits(8, 2)?;
    let hour = digits(11, 2)?;
    let minute = digits(14, 2)?;
    let second = digits(17, 2)?;
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut at = 19;
    let mut nanos: u32 = 0;
    if b.get(at) == Some(&b'.') {
        at += 1;
        let start = at;
        let mut scale: u32 = 100_000_000;
        while matches!(b.get(at), Some(d) if d.is_ascii_digit()) {
            if scale > 0 {
                nanos += u32::from(b[at] - b'0') * scale;
                scale /= 10;
            }
            at += 1;
        }
        if at == start {
            return None;
        }
    }
    let offset_seconds: i64 = match b.get(at) {
        Some(b'Z') => {
            at += 1;
            0
        }
        Some(sign @ (b'+' | b'-')) => {
            let oh = digits(at + 1, 2)?;
            if b.get(at + 3) != Some(&b':') {
                return None;
            }
            let om = digits(at + 4, 2)?;
            if oh > 23 || om > 59 {
                return None;
            }
            at += 6;
            let total = oh * 3600 + om * 60;
            if *sign == b'-' { -total } else { total }
        }
        _ => return None,
    };
    if at != b.len() {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days * 86400 + hour * 3600 + minute * 60 + second - offset_seconds;
    Some((seconds, nanos))
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn now_unix() -> (i64, u32) {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (
            i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
            d.subsec_nanos(),
        ),
        Err(_) => (0, 0),
    }
}

// ---------------------------------------------------------------------
// sanitizeSettings (internal/handlers/dashboard/settings.go) with
// the navVisibility / displayCurrency / whitelabel sub-sanitizers.
// ---------------------------------------------------------------------

fn nav_ids_from_list(value: &Value) -> Option<Vec<String>> {
    match value {
        Value::Array(items) => Some(
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect(),
        ),
        _ => None,
    }
}

fn nav_ids_in_shape(candidates: &[String], excluded: &[&str], limit: usize) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for candidate in candidates {
        let id = go_lower(go_trim_space(candidate));
        if id.is_empty()
            || id.len() > 32
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            continue;
        }
        if excluded.contains(&id.as_str()) || ids.contains(&id) {
            continue;
        }
        if ids.len() == limit {
            break;
        }
        ids.push(id);
    }
    ids
}

fn normalize_nav_visibility(value: &Value) -> Option<Value> {
    let container = value.as_object()?;
    let hidden_raw = container.get("hidden")?;
    let hidden = nav_ids_in_shape(&nav_ids_from_list(hidden_raw)?, &["settings"], 32);
    let mut out = Map::new();
    out.insert(
        "hidden".to_string(),
        Value::Array(hidden.into_iter().map(Value::String).collect()),
    );
    if let Some(order_raw) = container.get("order") {
        let order = nav_ids_in_shape(&nav_ids_from_list(order_raw)?, &[], 64);
        out.insert(
            "order".to_string(),
            Value::Array(order.into_iter().map(Value::String).collect()),
        );
    }
    Some(Value::Object(out))
}

fn normalize_currency_code(raw: &Value) -> Option<String> {
    let code = go_upper(go_trim_space(raw.as_str()?));
    if code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase()) {
        Some(code)
    } else {
        None
    }
}

fn currency_rate(value: &Value) -> Option<f64> {
    let rate = value.as_f64()?;
    if rate.is_nan() || rate.is_infinite() || rate <= 0.0 || rate > 1e9 {
        None
    } else {
        Some(rate)
    }
}

fn normalize_currency_rates(value: Option<&Value>) -> Map<String, Value> {
    let mut valid: Vec<(String, f64)> = Vec::new();
    if let Some(Value::Object(raw)) = value {
        for (key, candidate) in raw {
            let Some(code) = normalize_currency_code(&Value::String(key.clone())) else {
                continue;
            };
            let Some(rate) = currency_rate(candidate) else {
                continue;
            };
            if valid.iter().any(|(seen, _)| *seen == code) {
                continue;
            }
            valid.push((code, rate));
        }
    }
    valid.sort_by(|a, b| a.0.cmp(&b.0));
    valid.truncate(24);
    let mut out = Map::new();
    for (code, rate) in valid {
        if let Some(n) = Number::from_f64(rate) {
            out.insert(code, Value::Number(n));
        }
    }
    out
}

fn normalize_display_currency(value: &Value) -> Option<Value> {
    let container = value.as_object()?;
    let code = container.get("code").and_then(normalize_currency_code);
    let rates = normalize_currency_rates(container.get("rates"));
    if code.is_none() && rates.is_empty() {
        return None;
    }
    let show_both = container
        .get("showBoth")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut out = Map::new();
    out.insert("code".to_string(), s(code.as_deref().unwrap_or("USD")));
    out.insert("rates".to_string(), Value::Object(rates));
    out.insert("showBoth".to_string(), Value::Bool(show_both));
    if let Some(stamp) = container.get("updatedAt").and_then(Value::as_str)
        && parse_rfc3339(stamp).is_some()
    {
        out.insert("updatedAt".to_string(), s(stamp));
    }
    Some(Value::Object(out))
}

fn normalize_capped_text(value: &Value, max_runes: usize) -> Option<String> {
    let text = go_trim_space(value.as_str()?);
    Some(rune_prefix(text, max_runes.min(rune_count(text))))
}

fn normalize_logo_url(value: &Value, max_len: usize) -> Option<String> {
    let logo = go_trim_space(value.as_str()?);
    if logo.len() > max_len {
        return None;
    }
    if logo.is_empty() {
        return Some(String::new());
    }
    let scheme = go_url_scheme(logo)?;
    let is_local_path = scheme.is_empty() && logo.starts_with('/') && !logo.starts_with("//");
    if scheme != "https" && !is_local_path {
        return None;
    }
    Some(logo.to_string())
}

/// The scheme net/url.Parse resolves, or None where Parse errors
/// (control characters, invalid percent escapes, a colon in the
/// first path segment, a malformed authority).
fn go_url_scheme(raw: &str) -> Option<String> {
    if raw.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}') {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = |b: u8| b.is_ascii_hexdigit();
            if i + 2 >= bytes.len() || !hex(bytes[i + 1]) || !hex(bytes[i + 2]) {
                return None;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    // Scheme: ALPHA *( ALPHA / DIGIT / "+" / "-" / "." ) ":"
    let mut scheme = String::new();
    let mut rest = raw;
    if let Some(colon) = raw.find(':') {
        let candidate = &raw[..colon];
        let valid = !candidate.is_empty()
            && candidate.as_bytes()[0].is_ascii_alphabetic()
            && candidate
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        // A colon after a '/', '?' or '#' is path/query/fragment.
        let first_delim = raw.find(['/', '?', '#']).unwrap_or(usize::MAX);
        if valid && colon < first_delim {
            scheme = go_lower(candidate);
            rest = &raw[colon + 1..];
        } else if colon < first_delim {
            return None; // first path segment cannot contain colon
        }
    }
    if let Some(authority) = rest.strip_prefix("//") {
        let end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
        let authority = &authority[..end];
        let host = authority.rsplit('@').next().unwrap_or(authority);
        if host.starts_with('[') && !host.contains(']') {
            return None;
        }
        if host
            .chars()
            .any(|c| matches!(c, ' ' | '\\' | '^' | '`' | '{' | '|' | '}'))
        {
            return None;
        }
    }
    Some(scheme)
}

fn sanitize_whitelabel(settings: &mut Map<String, Value>) {
    let fields: [(&str, WhitelabelKind); 7] = [
        ("appName", WhitelabelKind::Text(60)),
        ("appLogoUrl", WhitelabelKind::Logo(500)),
        ("appDescription", WhitelabelKind::Text(200)),
        ("appTagline", WhitelabelKind::Text(80)),
        ("loginLogo", WhitelabelKind::Logo(500)),
        ("trayAppName", WhitelabelKind::Text(60)),
        ("trayIcon", WhitelabelKind::Logo(500)),
    ];
    for (key, kind) in fields {
        let Some(value) = settings.get(key).cloned() else {
            continue;
        };
        let normalized = match kind {
            WhitelabelKind::Text(max) => normalize_capped_text(&value, max),
            WhitelabelKind::Logo(max) => normalize_logo_url(&value, max),
        };
        match normalized {
            Some(text) if !text.is_empty() => {
                settings.insert(key.to_string(), Value::String(text));
            }
            _ => {
                settings.remove(key);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum WhitelabelKind {
    Text(usize),
    Logo(usize),
}

/// Port of `CoreSettingsJSON`: sanitizeSettings over a raw
/// settings object (or null).
pub fn core_settings_json(state: String) -> Result<String, String> {
    let Some(parsed) = parse_state(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    let raw = match &parsed {
        Value::Null => Map::new(),
        Value::Object(map) => map.clone(),
        _ => return Ok(BAD_STATE.to_string()),
    };
    let has_password = matches!(raw.get("password"), Some(Value::String(p)) if !p.is_empty());
    let mut out = raw;
    for key in [
        "password",
        "oidcClientSecret",
        "webhookSecret",
        "ssoLastTestOk",
    ] {
        out.remove(key);
    }
    if let Some(value) = out.get("navVisibility").cloned() {
        match normalize_nav_visibility(&value) {
            Some(normalized) => {
                out.insert("navVisibility".to_string(), normalized);
            }
            None => {
                out.remove("navVisibility");
            }
        }
    }
    if let Some(value) = out.get("displayCurrency").cloned() {
        match normalize_display_currency(&value) {
            Some(normalized) => {
                out.insert("displayCurrency".to_string(), normalized);
            }
            None => {
                out.remove("displayCurrency");
            }
        }
    }
    sanitize_whitelabel(&mut out);
    out.insert("hasPassword".to_string(), Value::Bool(has_password));
    Ok(canonical(&Value::Object(out)))
}

// ---------------------------------------------------------------------
// sanitizeProviderConnection (connections_sanitize.go) with the
// masks, expiry status, media gate and effective-status
// classification (providers/connection_status.go +
// errorclassify_detect.go).
// ---------------------------------------------------------------------

struct Connection {
    id: String,
    provider: String,
    auth_type: String,
    name: Option<String>,
    email: Option<String>,
    priority: Option<i64>,
    is_active: i64,
    data: String,
    created_at: String,
    updated_at: String,
    expires_at: Option<String>,
    expiry_type: String,
    alert_days: Option<i64>,
    last_checked: Option<String>,
    note: Option<String>,
}

fn parse_connection(value: &Value) -> Option<Connection> {
    let map = as_object(value)?;
    // Fields the sanitizer does not read still validate on
    // unmarshal into models.ProviderConnection.
    let _ = get_string_opt(map, "lastUsedAt")?;
    let _ = get_int_opt(map, "consecutiveUseCount")?;
    Some(Connection {
        id: get_string(map, "id")?,
        provider: get_string(map, "provider")?,
        auth_type: get_string(map, "authType")?,
        name: get_string_opt(map, "name")?,
        email: get_string_opt(map, "email")?,
        priority: get_int_opt(map, "priority")?,
        is_active: get_int(map, "isActive")?,
        data: get_string(map, "data")?,
        created_at: get_string(map, "createdAt")?,
        updated_at: get_string(map, "updatedAt")?,
        expires_at: get_string_opt(map, "expiresAt")?,
        expiry_type: get_string(map, "expiryType")?,
        alert_days: get_int_opt(map, "alertDays")?,
        last_checked: get_string_opt(map, "lastChecked")?,
        note: get_string_opt(map, "note")?,
    })
}

fn mask_connection_name(name: &str) -> String {
    if rune_count(name) > 16 && has_long_token(name) {
        format!("{}***", rune_prefix(name, 8))
    } else {
        name.to_string()
    }
}

/// `[A-Za-z0-9_-]{32,}` anywhere in the string.
fn has_long_token(text: &str) -> bool {
    let mut run = 0usize;
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
            run += 1;
            if run >= 32 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

fn mask_secret(secret: &str) -> String {
    let n = rune_count(secret);
    if n <= 12 {
        return "***".to_string();
    }
    format!(
        "{}{}{}",
        rune_prefix(secret, 6),
        "\u{2022}".repeat(n - 10),
        rune_suffix(secret, 4)
    )
}

/// Go `fmt.Sprintf("%v", v)` for a JSON-decoded value.
fn go_sprintf_v(value: &Value) -> String {
    match value {
        Value::Null => "<nil>".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match n.as_f64() {
            // %v on float64 is %g with the smallest precision.
            Some(f) => go_format_g(f),
            None => n.to_string(),
        },
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(go_sprintf_v).collect();
            format!("[{}]", parts.join(" "))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|k| format!("{}:{}", k, go_sprintf_v(&map[*k])))
                .collect();
            format!("map[{}]", parts.join(" "))
        }
    }
}

/// Go %g default formatting for float64 (strconv 'g', -1 prec,
/// exponent outside [1e-4, 1e21) for %v... the %v verb uses the
/// smallest number of digits and switches at exponent < -4 or
/// >= 21).
fn go_format_g(f: f64) -> String {
    if f == 0.0 {
        return if f.is_sign_negative() {
            "-0".to_string()
        } else {
            "0".to_string()
        };
    }
    let abs = f.abs();
    if !(1e-4..1e21).contains(&abs) {
        let text = format!("{f:e}");
        let (mantissa, exponent) = text.split_once('e').unwrap_or((text.as_str(), "0"));
        let exponent: i32 = exponent.parse().unwrap_or(0);
        // Go %g keeps at least two exponent digits.
        return format!("{mantissa}e{exponent:+03}");
    }
    format!("{f}")
}

fn connection_expiry_status(
    expires_at: Option<&str>,
    alert_days: Option<i64>,
    now: (i64, u32),
) -> &'static str {
    let Some(expires) = expires_at.filter(|text| !text.is_empty()) else {
        return "unknown";
    };
    let Some(expiry) = parse_rfc3339(expires) else {
        return "unknown";
    };
    if now >= expiry {
        return "expired";
    }
    let days = alert_days.unwrap_or(7);
    // time.Duration(days) * 24 * time.Hour, wrapping like Go.
    let window_ns = days.wrapping_mul(24 * 3600 * 1_000_000_000);
    let diff_ns = (expiry.0 - now.0)
        .saturating_mul(1_000_000_000)
        .saturating_add(i64::from(expiry.1) - i64::from(now.1));
    if diff_ns <= window_ns {
        "expiring_soon"
    } else {
        "active"
    }
}

fn parse_media_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_f64().map(|f| f != 0.0),
        Value::String(text) => match go_lower(go_trim_space(text)).as_str() {
            "false" | "0" => Some(false),
            "true" | "1" => Some(true),
            _ => None,
        },
        _ => None,
    }
}

fn is_kind_disabled(value: Option<&Value>, kind: &str) -> bool {
    let Some(Value::Array(items)) = value else {
        return false;
    };
    items.iter().any(|item| match item.as_str() {
        Some(k) => k == "media" || (!kind.is_empty() && k == kind),
        None => false,
    })
}

fn is_connection_media_active(data_json: &str) -> bool {
    if go_trim_space(data_json).is_empty() {
        return true;
    }
    let Some(parsed) = parse_state(data_json) else {
        return true;
    };
    let Some(data) = parsed.as_object() else {
        return true;
    };
    for key in ["mediaEnabled", "isMediaActive"] {
        if let Some(v) = data.get(key)
            && parse_media_bool(v) == Some(false)
        {
            return false;
        }
    }
    if is_kind_disabled(data.get("disabledKinds"), "") {
        return false;
    }
    if let Some(psd) = data.get("providerSpecificData").and_then(Value::as_object) {
        for key in ["mediaEnabled", "isMediaActive"] {
            if let Some(v) = psd.get(key)
                && parse_media_bool(v) == Some(false)
            {
                return false;
            }
        }
        if is_kind_disabled(psd.get("disabledKinds"), "") {
            return false;
        }
    }
    true
}

fn has_active_cooldown(data_json: &str, now: (i64, u32)) -> bool {
    if go_trim_space(data_json).is_empty() {
        return false;
    }
    if !data_json.contains("\"modelLock_") && !data_json.contains("\"rateLimitedUntil\"") {
        return false;
    }
    let Some(parsed) = parse_state(data_json) else {
        return false;
    };
    let Some(data) = parsed.as_object() else {
        return false;
    };
    data.iter().any(|(key, value)| {
        if key != "rateLimitedUntil" && !key.starts_with("modelLock_") {
            return false;
        }
        let Some(text) = value.as_str() else {
            return false;
        };
        if go_trim_space(text).is_empty() {
            return false;
        }
        matches!(parse_rfc3339(text), Some(t) if now < t)
    })
}

const QUOTA_PATTERNS: &[&str] = &[
    "monthly limit",
    "monthly quota",
    "per month limit",
    "per-month limit",
    "quota exceeded",
    "exceeded quota",
    "exceed quota",
    "exceeded your current quota",
    "insufficient quota",
    "insufficient balance",
    "insufficient credit",
    "billing cap",
    "credit exhausted",
    "credits exhausted",
    "out of credits",
    "no remaining credit",
    "hard limit",
    "plan limit",
    "resource exhausted",
    "individual quota reached",
    "enable overages",
    "billing required",
    "payment required",
    "balance=0",
    "frequency limit",
];

const RATE_LIMIT_PATTERNS: &[&str] = &[
    "rate limit",
    "rate_limit",
    "ratelimit",
    "too many requests",
    "resource_exhausted",
    "resource has been exhausted",
    "requests per minute",
    "rpm limit",
    "tpm limit",
    "tokens per minute",
    "requests per day",
    "rpd limit",
    "429",
];

const PERMANENT_PATTERNS: &[&str] = &[
    "invalid api key",
    "invalid_api_key",
    "invalid key",
    "apikey is invalid",
    "incorrect api key",
    "unauthorized",
    "authentication_error",
    "authentication failed",
    "permission denied",
    "access denied",
    "not authorized",
    "invalid_grant",
    "invalid_token",
    "token expired",
    "token has expired",
    "revoked",
    "no credentials",
    "account suspended",
    "account disabled",
    "not found",
    "this service has been disabled in this account",
    "tos_violation",
];

const THROTTLE_PATTERNS: &[&str] = &[
    "per minute",
    "per-minute",
    "per second",
    "per-second",
    "per hour",
    "requests per minute",
    "requests per second",
    "tokens per minute",
    "tokens per second",
    "rpm limit",
    "tpm limit",
    "rps limit",
    "too many requests",
];

fn looks_like(error_text: &str, patterns: &[&str]) -> bool {
    if error_text.is_empty() {
        return false;
    }
    let lower = go_lower(error_text);
    patterns.iter().any(|pat| lower.contains(pat))
}

fn effective_status(is_active: i64, test_status: &str, cooldown: bool, last_error: &str) -> String {
    if is_active != 1 {
        return "disabled".to_string();
    }
    let mut status = go_lower(go_trim_space(test_status));
    if status == "unknown" {
        status = String::new();
    }
    if status.is_empty() {
        if cooldown && looks_like(last_error, THROTTLE_PATTERNS) {
            return "rate_limited".to_string();
        }
        if looks_like(last_error, QUOTA_PATTERNS) {
            return "quota_exhausted".to_string();
        }
        if cooldown && looks_like(last_error, RATE_LIMIT_PATTERNS) {
            return "rate_limited".to_string();
        }
        if looks_like(last_error, PERMANENT_PATTERNS) {
            return "unavailable".to_string();
        }
        if cooldown {
            return "unavailable".to_string();
        }
        return "active".to_string();
    }
    if cooldown && looks_like(last_error, THROTTLE_PATTERNS) {
        return "rate_limited".to_string();
    }
    if looks_like(last_error, QUOTA_PATTERNS) {
        return "quota_exhausted".to_string();
    }
    if cooldown && looks_like(last_error, RATE_LIMIT_PATTERNS) {
        return "rate_limited".to_string();
    }
    if looks_like(last_error, PERMANENT_PATTERNS) {
        return "unavailable".to_string();
    }
    if status == "unavailable" && !cooldown {
        return "active".to_string();
    }
    status
}

fn status_variant(is_active: i64, effective: &str) -> &'static str {
    if is_active != 1 {
        return "default";
    }
    match effective {
        "active" | "success" => "success",
        "rate_limited" => "warn",
        "error" | "expired" | "unavailable" | "quota_exhausted" | "reauth_required" => "error",
        _ => "default",
    }
}

fn sanitize_connection(c: &Connection) -> Value {
    let mut safe = Map::new();
    safe.insert("id".to_string(), s(&c.id));
    safe.insert("provider".to_string(), s(&c.provider));
    safe.insert("authType".to_string(), s(&c.auth_type));
    safe.insert("isActive".to_string(), num(c.is_active));
    safe.insert("createdAt".to_string(), s(&c.created_at));
    safe.insert("updatedAt".to_string(), s(&c.updated_at));
    if let Some(name) = &c.name {
        safe.insert("name".to_string(), s(&mask_connection_name(name)));
    }
    if let Some(email) = &c.email {
        safe.insert("email".to_string(), s(email));
    }
    if let Some(priority) = c.priority {
        safe.insert("priority".to_string(), num(priority));
    }
    if go_trim_space(&c.data).is_empty() {
        return Value::Object(safe);
    }
    let Some(parsed) = parse_state(&c.data) else {
        return Value::Object(safe);
    };
    let Some(data) = parsed.as_object() else {
        return Value::Object(safe);
    };
    let secret = ["accessToken", "apiKey"].iter().find_map(|field| {
        data.get(*field)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    });
    if let Some(secret) = secret {
        safe.insert("apiKeyMasked".to_string(), s(&mask_secret(secret)));
    }
    for field in [
        "displayName",
        "defaultModel",
        "testStatus",
        "lastError",
        "lastErrorAt",
        "errorCode",
        "expiresAt",
        "lastUsedAt",
        "consecutiveUseCount",
        "globalPriority",
        "plan",
        "message",
        "backoffLevel",
        "rateLimitedUntil",
        "rateLimit",
        "rateLimitsByModel",
        "ignoreRateLimit",
        "freebuffModel",
        "assignedModel",
        "freebucks",
        "allowPrivateNetworking",
    ] {
        let Some(value) = data.get(field).filter(|v| !v.is_null()) else {
            continue;
        };
        if field == "lastError" {
            match value {
                Value::Object(m) => {
                    let message = m
                        .get("message")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty());
                    let error = m
                        .get("error")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty());
                    // json.Marshal of the map: canonical sorted
                    // keys, float64 numbers (Go map order is
                    // randomized; the wrapper canonicalizes the
                    // whole result, and this embedded string is
                    // the one place order could leak — recorded
                    // with the wrapper's canonical sort).
                    let text = message
                        .or(error)
                        .map(str::to_string)
                        .unwrap_or_else(|| canonical(value));
                    safe.insert(field.to_string(), s(&text));
                    if let Some(model) = m
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                    {
                        safe.insert("lastErrorModel".to_string(), s(model));
                    }
                    if let Some(source) = m
                        .get("source")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                    {
                        safe.insert("lastErrorSource".to_string(), s(source));
                    }
                }
                Value::String(text) => {
                    safe.insert(field.to_string(), s(text));
                }
                other => {
                    safe.insert(field.to_string(), s(&go_sprintf_v(other)));
                }
            }
        } else {
            safe.insert(field.to_string(), canonical_value(value));
        }
    }
    for (key, value) in data {
        if key.starts_with("modelLock_") && !value.is_null() {
            safe.insert(key.clone(), canonical_value(value));
        }
    }
    if let Some(expires) = c.expires_at.as_deref().filter(|text| !text.is_empty()) {
        safe.insert("expiresAt".to_string(), s(expires));
    }
    if !c.expiry_type.is_empty() {
        safe.insert("expiryType".to_string(), s(&c.expiry_type));
    }
    if let Some(alert_days) = c.alert_days {
        safe.insert("alertDays".to_string(), num(alert_days));
    }
    if let Some(checked) = c.last_checked.as_deref().filter(|text| !text.is_empty()) {
        safe.insert("lastChecked".to_string(), s(checked));
    }
    if let Some(note) = c.note.as_deref().filter(|text| !text.is_empty()) {
        safe.insert("note".to_string(), s(note));
    }
    let now = now_unix();
    safe.insert(
        "expiryStatus".to_string(),
        s(connection_expiry_status(
            c.expires_at.as_deref(),
            c.alert_days,
            now,
        )),
    );
    if let Some(psd) = data.get("providerSpecificData").and_then(Value::as_object) {
        let mut out = Map::new();
        for field in [
            "baseUrl",
            "azureEndpoint",
            "deployment",
            "apiVersion",
            "accountId",
            "vertexApiVersion",
            "region",
            "projectId",
            "resourceUrl",
            "proxyPoolId",
            "connectionProxyEnabled",
            "connectionProxyUrl",
            "connectionNoProxy",
            "githubLogin",
            "githubName",
            "githubEmail",
            "githubUserId",
            "username",
            "firstName",
            "lastName",
            "authMethod",
            "authKind",
            "profileArn",
            "accessKeyId",
            "profile",
            "disabledKinds",
            "mediaEnabled",
            "isMediaActive",
            "enabledModels",
            "chatgptPlanType",
        ] {
            if let Some(value) = psd.get(field).filter(|v| !v.is_null()) {
                out.insert(field.to_string(), canonical_value(value));
            }
        }
        if !out.is_empty() {
            safe.insert("providerSpecificData".to_string(), Value::Object(out));
        }
    }
    let media = is_connection_media_active(&c.data);
    safe.insert("mediaEnabled".to_string(), Value::Bool(media));
    safe.insert("isMediaActive".to_string(), Value::Bool(media));
    let test_status = safe
        .get("testStatus")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let last_error = safe
        .get("lastError")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let cooldown = has_active_cooldown(&c.data, now);
    let effective = effective_status(c.is_active, &test_status, cooldown, &last_error);
    safe.insert(
        "isEffectivelyActive".to_string(),
        Value::Bool(matches!(effective.as_str(), "active" | "success")),
    );
    safe.insert(
        "statusVariant".to_string(),
        s(status_variant(c.is_active, &effective)),
    );
    safe.insert("effectiveStatus".to_string(), s(&effective));
    Value::Object(safe)
}

/// Port of `CoreConnectionJSON`: sanitizeProviderConnection over
/// one models.ProviderConnection row.
pub fn core_connection_json(state: String) -> Result<String, String> {
    let Some(parsed) = parse_state(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    let Some(connection) = parse_connection(&parsed) else {
        return Ok(BAD_STATE.to_string());
    };
    Ok(canonical(&sanitize_connection(&connection)))
}

// ---------------------------------------------------------------------
// Provider catalog (internal/providers/category.go,
// provider_registry.go, aliases.go). Registry meta is recorded
// exactly for this port's two providers; other ids resolve
// found=false here even when the full registry knows them (the
// isNoAuth/isChat classification still covers every registry id
// through the recorded sets in catalog_data.rs).
// ---------------------------------------------------------------------

fn provider_meta(id: &str) -> Option<Value> {
    // Struct declaration order, json/v2 omitempty: empty strings
    // and empty slices omitted, false/0 scalars kept.
    match id {
        "opencode" => Some(obj(vec![
            ("id", s("opencode")),
            ("name", s("OpenCode Free")),
            ("alias", s("oc")),
            ("category", s("free")),
            ("authType", s("")),
            ("color", s("#E87040")),
            ("icon", s("terminal")),
            ("priority", num(40)),
            ("noAuth", Value::Bool(true)),
            ("hidden", Value::Bool(false)),
            ("usage", Value::Bool(false)),
            ("passthroughModels", Value::Bool(false)),
            ("mediaPriority", num(0)),
            ("serviceKinds", Value::Array(vec![s("llm"), s("systemone")])),
            (
                "modelsFetcher",
                obj(vec![
                    ("url", s("https://opencode.ai/zen/v1/models")),
                    ("type", s("opencode-free")),
                ]),
            ),
        ])),
        "kilocode" => Some(obj(vec![
            ("id", s("kilocode")),
            ("name", s("Kilo Code")),
            ("alias", s("kc")),
            ("category", s("oauth")),
            ("authType", s("")),
            ("color", s("#FF6B35")),
            ("icon", s("code")),
            ("priority", num(0)),
            ("noAuth", Value::Bool(false)),
            ("hidden", Value::Bool(false)),
            ("usage", Value::Bool(false)),
            ("passthroughModels", Value::Bool(false)),
            ("mediaPriority", num(0)),
            ("serviceKinds", Value::Array(vec![s("llm")])),
            ("website", s("https://kilocode.ai")),
            ("notice", obj(vec![("signupUrl", s("https://kilocode.ai"))])),
            (
                "modelsFetcher",
                obj(vec![
                    ("url", s("https://api.kilo.ai/api/gateway/models")),
                    ("type", s("openrouter-free")),
                ]),
            ),
        ])),
        _ => None,
    }
}

fn meta_category(id: &str) -> Option<&'static str> {
    match id {
        "opencode" => Some("free"),
        "kilocode" => Some("oauth"),
        _ => None,
    }
}

fn section_category(category: &str) -> &str {
    if category == "free" {
        "freeTier"
    } else {
        category
    }
}

fn category_label(category: &str) -> &'static str {
    match section_category(category) {
        "custom" => "Compatible Endpoints",
        "oauth" => "OAuth Providers",
        "freeTier" => "Free Tier Providers",
        "apikey" => "API Key Providers",
        "webCookie" => "Web Cookie Providers",
        _ => "Other Providers",
    }
}

fn resolve_alias(id: &str) -> &str {
    PROVIDER_ALIASES
        .iter()
        .find(|(alias, _)| *alias == id)
        .map_or(id, |(_, canonical)| canonical)
}

fn is_custom_compatible(id: &str) -> bool {
    let lower = go_lower(go_trim_space(id));
    lower.starts_with("openai-compatible-")
        || lower.starts_with("anthropic-compatible-")
        || lower.starts_with("custom-embedding-")
}

/// GetProviderMeta classification: (found in registry-or-alias-or
/// -custom, canonical registry id if any).
fn classify_meta(id: &str) -> (bool, Option<&'static str>) {
    let key = go_trim_space(id);
    if let Some(canonical) = REGISTRY_IDS.iter().find(|known| **known == key) {
        return (true, Some(canonical));
    }
    let lowered = go_lower(key);
    if let Some((_, canonical)) = PROVIDER_ALIASES.iter().find(|(alias, _)| *alias == lowered)
        && REGISTRY_IDS.contains(canonical)
    {
        return (true, Some(canonical));
    }
    if is_custom_compatible(key) {
        return (true, None);
    }
    (false, None)
}

fn is_no_auth_meta(id: &str) -> bool {
    match classify_meta(id) {
        (true, Some(canonical)) => NO_AUTH_REGISTRY_IDS.contains(&canonical),
        _ => false,
    }
}

fn is_chat_meta(id: &str) -> bool {
    match classify_meta(id) {
        (true, Some(canonical)) => CHAT_REGISTRY_IDS.contains(&canonical),
        // Custom compatible endpoints declare no service kinds,
        // which IsChatMeta treats as an LLM provider.
        (true, None) => true,
        (false, _) => false,
    }
}

fn get_provider_alias(id: &str) -> &str {
    REGISTRY_ALIASES
        .iter()
        .find(|(provider, alias)| *provider == id && !alias.is_empty())
        .map_or(id, |(_, alias)| alias)
}

/// Port of `CoreCatalogJSON`: the registry entry for one
/// provider id exactly as stored, plus label/section/alias.
pub fn core_catalog_json(state: String) -> Result<String, String> {
    let Some(parsed) = parse_state(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    let Some(map) = as_object(&parsed) else {
        return Ok(BAD_STATE.to_string());
    };
    let Some(id) = get_string(map, "id") else {
        return Ok(BAD_STATE.to_string());
    };
    let meta = provider_meta(&id);
    let found = meta.is_some();
    let (meta_value, raw, label, section) = match (&meta, meta_category(&id)) {
        (Some(meta), Some(category)) => (
            meta.clone(),
            s(&go_marshal(meta)),
            s(category_label(category)),
            s(section_category(category)),
        ),
        _ => (Value::Null, Value::Null, Value::Null, Value::Null),
    };
    Ok(canonical(&obj(vec![
        ("found", Value::Bool(found)),
        ("meta", meta_value),
        ("raw", raw),
        ("categoryLabel", label),
        ("section", section),
        ("isNoAuth", Value::Bool(is_no_auth_meta(&id))),
        ("isChat", Value::Bool(is_chat_meta(&id))),
        ("modelPrefix", s(get_provider_alias(&id))),
    ])))
}

/// Port of `CoreCatalogConstantsJSON`: category order/labels,
/// service-kind labels, reserved prefixes, and NoAuthProviders
/// filtered to opencode/kilocode (wrapper-side filtering).
pub fn core_catalog_constants_json(state: String) -> Result<String, String> {
    let Some(parsed) = parse_state(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    let Some(map) = as_object(&parsed) else {
        return Ok(BAD_STATE.to_string());
    };
    let Some(category) = get_string(map, "category") else {
        return Ok(BAD_STATE.to_string());
    };
    let mut labels = Map::new();
    for cat in [
        "custom",
        "oauth",
        "freeTier",
        "free",
        "apikey",
        "webCookie",
        "",
        "bogus",
        "FREE",
    ] {
        labels.insert(cat.to_string(), s(category_label(cat)));
    }
    labels.insert(category.clone(), s(category_label(&category)));
    let service_kinds = obj(vec![
        ("llm", s("LLM")),
        ("embedding", s("Embedding")),
        ("image", s("Text to Image")),
        ("imageToText", s("Image to Text")),
        ("tts", s("Text To Speech")),
        ("stt", s("Speech To Text")),
        ("webSearch", s("Web Search")),
        ("webFetch", s("Web Fetch")),
        ("video", s("Video")),
        ("music", s("Music")),
    ]);
    // NoAuthProviders sorted by priority then id, filtered to
    // this port's two ids: only opencode qualifies (kilocode is
    // an OAuth registry entry with noAuth unset).
    let filtered = provider_meta("opencode").expect("opencode meta");
    Ok(canonical(&obj(vec![
        (
            "categoryOrder",
            Value::Array(CATEGORY_ORDER.iter().map(|c| s(c)).collect()),
        ),
        ("categoryLabels", Value::Object(labels)),
        ("serviceKindLabels", service_kinds),
        (
            "reservedPrefixes",
            Value::Array(RESERVED_PREFIXES.iter().map(|p| s(p)).collect()),
        ),
        ("noAuthFiltered", Value::Array(vec![filtered.clone()])),
        (
            "noAuthFilteredRaw",
            Value::Array(vec![s(&go_marshal(&filtered))]),
        ),
        ("noAuthTotal", num(NO_AUTH_TOTAL as i64)),
    ])))
}

// ---------------------------------------------------------------------
// resolveComboStrategy (internal/db/combos.go) + models.Combo
// JSON marshal shape.
// ---------------------------------------------------------------------

/// Port of `CoreComboJSON`.
pub fn core_combo_json(state: String) -> Result<String, String> {
    let Some(parsed) = parse_state(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    let Some(map) = as_object(&parsed) else {
        return Ok(BAD_STATE.to_string());
    };
    // combo: models.Combo (null/missing reads as the zero combo)
    let combo_value = field(map, "combo").cloned().unwrap_or(Value::Null);
    let Some(combo_map) = as_object(&combo_value) else {
        return Ok(BAD_STATE.to_string());
    };
    let (
        Some(id),
        Some(name),
        Some(kind),
        Some(models),
        Some(_strategy),
        Some(created),
        Some(updated),
        Some(match_rules),
        Some(custom_prompt),
        Some(auto_members),
    ) = (
        get_string(combo_map, "id"),
        get_string(combo_map, "name"),
        get_string_opt(combo_map, "kind"),
        get_string(combo_map, "models"),
        get_string(combo_map, "strategy"),
        get_string(combo_map, "createdAt"),
        get_string(combo_map, "updatedAt"),
        get_string(combo_map, "matchRules"),
        get_string(combo_map, "customPrompt"),
        get_string_slice(combo_map, "autoMembers"),
    )
    else {
        return Ok(BAD_STATE.to_string());
    };
    // settings: null (no settings row) or the strategy fields.
    let settings_value = field(map, "settings").cloned().unwrap_or(Value::Null);
    let strategy = if settings_value.is_null() {
        "fallback".to_string()
    } else {
        let Some(settings_map) = as_object(&settings_value) else {
            return Ok(BAD_STATE.to_string());
        };
        let Some(global) = get_string(settings_map, "comboStrategy") else {
            return Ok(BAD_STATE.to_string());
        };
        // comboStrategies: map[string]db.ComboStrategy; every
        // entry validates on unmarshal, only `strategy` is read.
        let mut per_combo: Option<String> = None;
        match field(settings_map, "comboStrategies") {
            None | Some(Value::Null) => {}
            Some(Value::Object(strategies)) => {
                for (combo_name, entry) in strategies {
                    let Some(entry_map) = as_object(entry) else {
                        return Ok(BAD_STATE.to_string());
                    };
                    let Some(entry_strategy) = get_string(entry_map, "strategy") else {
                        return Ok(BAD_STATE.to_string());
                    };
                    // Remaining ComboStrategy fields validate too.
                    let valid = get_int(entry_map, "stickyLimit").is_some()
                        && get_string(entry_map, "judgeModel").is_some()
                        && get_string(entry_map, "intentModel").is_some()
                        && get_string(entry_map, "intentVocabulary").is_some()
                        && get_string(entry_map, "intentMembers").is_some()
                        && get_int(entry_map, "firstTokenTimeoutMs").is_some()
                        && get_int_opt(entry_map, "firstTokenGraceMs").is_some()
                        && get_string(entry_map, "smartPolicy").is_some()
                        && matches!(
                            field(entry_map, "sessionSticky"),
                            None | Some(Value::Null) | Some(Value::Bool(_))
                        )
                        && matches!(
                            field(entry_map, "confidenceThreshold"),
                            None | Some(Value::Null) | Some(Value::Number(_))
                        )
                        && get_string(entry_map, "routerModel").is_some()
                        && get_bool(entry_map, "respectStoredOrder").is_some()
                        && get_string_slice(entry_map, "fallbackCombos").is_some()
                        && get_int(entry_map, "budgetCalls").is_some()
                        && get_int(entry_map, "budgetWindowMs").is_some()
                        && get_string(entry_map, "contextWindowMode").is_some()
                        && get_int(entry_map, "contextWindow").is_some()
                        && match field(entry_map, "weights") {
                            None | Some(Value::Null) => true,
                            Some(Value::Object(weights)) => {
                                weights.values().all(|w| w.as_i64().is_some())
                            }
                            Some(_) => false,
                        };
                    if !valid {
                        return Ok(BAD_STATE.to_string());
                    }
                    if *combo_name == name {
                        per_combo = Some(entry_strategy);
                    }
                }
            }
            Some(_) => return Ok(BAD_STATE.to_string()),
        }
        match per_combo.filter(|text| !text.is_empty()) {
            Some(text) => text,
            None if !global.is_empty() => global,
            None => "fallback".to_string(),
        }
    };
    // models.Combo marshal: declaration order; kind is a pointer
    // (omitted when nil), matchRules/customPrompt empty strings
    // omitted, autoMembers empty slice omitted.
    let mut combo = Map::new();
    combo.insert("id".to_string(), s(&id));
    combo.insert("name".to_string(), s(&name));
    // json/v2 omitempty also omits a pointer to the empty string.
    if let Some(kind) = kind.as_deref().filter(|text| !text.is_empty()) {
        combo.insert("kind".to_string(), s(kind));
    }
    combo.insert("models".to_string(), s(&models));
    combo.insert("strategy".to_string(), s(&strategy));
    combo.insert("createdAt".to_string(), s(&created));
    combo.insert("updatedAt".to_string(), s(&updated));
    if !match_rules.is_empty() {
        combo.insert("matchRules".to_string(), s(&match_rules));
    }
    if !custom_prompt.is_empty() {
        combo.insert("customPrompt".to_string(), s(&custom_prompt));
    }
    if let Some(members) = &auto_members
        && !members.is_empty()
    {
        combo.insert(
            "autoMembers".to_string(),
            Value::Array(members.iter().map(|m| s(m)).collect()),
        );
    }
    let combo = Value::Object(combo);
    Ok(canonical(&obj(vec![
        ("combo", combo.clone()),
        ("raw", s(&go_marshal(&combo))),
    ])))
}

// ---------------------------------------------------------------------
// providers/client helpers (connections.go): usage eligibility,
// unique providers, connection sort, positive-int query parsing.
// ---------------------------------------------------------------------

const USAGE_SUPPORTED: &[&str] = &[
    "agy-acp",
    "antigravity",
    "autoclaw",
    "claude",
    "clinepass",
    "cloudflare-ai",
    "codebuddy-cn",
    "codebuddy-intl",
    "codex",
    "commandcode",
    "commandcode-go",
    "commandcode-goat",
    "deeprelay",
    "deepseek",
    "gemini-cli",
    "gemini-web",
    "github",
    "glm",
    "glm-cn",
    "grok-cli",
    "groq",
    "kimi",
    "kiro",
    "minimax",
    "minimax-cn",
    "minimax-code",
    "minimax-code-global",
    "ollama",
    "opendesign",
    "free-pi",
    "freebuff",
    "opencode-acp",
    "opencode-go",
    "opencode-zen",
    "qoder",
    "qoder-cn",
    "qoder-team",
    "synthetic",
    "trae",
    "vercel-ai-gateway",
    "xiaomi-mimo",
    "zed",
    "zcode",
];

const USAGE_APIKEY: &[&str] = &[
    "clinepass",
    "cloudflare-ai",
    "codebuddy-cn",
    "codebuddy-intl",
    "commandcode",
    "commandcode-go",
    "commandcode-goat",
    "deeprelay",
    "deepseek",
    "gemini-web",
    "glm",
    "glm-cn",
    "groq",
    "kimi",
    "kiro",
    "minimax",
    "minimax-cn",
    "ollama",
    "free-pi",
    "freebuff",
    "opencode-go",
    "opencode-zen",
    "opendesign",
    "qoder",
    "qoder-cn",
    "qoder-team",
    "synthetic",
    "vercel-ai-gateway",
    "xiaomi-mimo",
];

fn connection_has_quota_headers(c: &Connection) -> bool {
    // The only KnownProviders preset declaring QuotaHeaders is
    // megaseek (providers_known.go).
    if resolve_alias(&c.provider) == "megaseek" {
        return true;
    }
    if c.data.is_empty() {
        return false;
    }
    let Some(parsed) = parse_state(&c.data) else {
        return false;
    };
    let Some(data) = parsed.as_object() else {
        return false;
    };
    match data
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .and_then(|psd| psd.get("quotaHeaders"))
    {
        Some(Value::Object(names)) => !names.is_empty(),
        _ => false,
    }
}

fn is_usage_eligible(c: &Connection) -> bool {
    let resolved = resolve_alias(&c.provider);
    if !USAGE_SUPPORTED.contains(&c.provider.as_str()) && !USAGE_SUPPORTED.contains(&resolved) {
        return connection_has_quota_headers(c);
    }
    c.auth_type == "oauth"
        || c.auth_type == "mcode-lease"
        || USAGE_APIKEY.contains(&c.provider.as_str())
        || USAGE_APIKEY.contains(&resolved)
}

fn parse_positive_int_query(v: &str, fallback: i64) -> i64 {
    // strconv.Atoi(strings.TrimSpace(v)), positive only.
    let text = go_trim_space(v);
    let digits = text
        .strip_prefix('+')
        .or_else(|| text.strip_prefix('-'))
        .unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return fallback;
    }
    match text.parse::<i64>() {
        Ok(n) if n > 0 => n,
        _ => fallback,
    }
}

/// Port of `CoreClientJSON`.
pub fn core_client_json(state: String) -> Result<String, String> {
    let Some(parsed) = parse_state(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    let Some(map) = as_object(&parsed) else {
        return Ok(BAD_STATE.to_string());
    };
    let Some(_sort_mode) = get_string(map, "sortMode") else {
        return Ok(BAD_STATE.to_string());
    };
    let mut connections: Vec<Connection> = Vec::new();
    match field(map, "connections") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                if item.is_null() {
                    // A nil *ProviderConnection panics in the
                    // original helpers.
                    return Err(
                        "runtime error: invalid memory address or nil pointer dereference"
                            .to_string(),
                    );
                }
                let Some(connection) = parse_connection(item) else {
                    return Ok(BAD_STATE.to_string());
                };
                connections.push(connection);
            }
        }
        Some(_) => return Ok(BAD_STATE.to_string()),
    }
    let eligible: Vec<Value> = connections
        .iter()
        .map(|c| Value::Bool(is_usage_eligible(c)))
        .collect();
    let mut unique: Vec<&str> = connections.iter().map(|c| c.provider.as_str()).collect();
    unique.sort_unstable();
    unique.dedup();
    let mut sorted: Vec<&Connection> = connections.iter().collect();
    sorted.sort_by(|a, b| {
        if a.provider != b.provider {
            let order = |provider: &str| {
                USAGE_SUPPORTED
                    .iter()
                    .position(|p| *p == provider)
                    .unwrap_or(USAGE_SUPPORTED.len())
            };
            let (oa, ob) = (order(&a.provider), order(&b.provider));
            if oa != ob {
                return oa.cmp(&ob);
            }
            return a.provider.cmp(&b.provider);
        }
        let (pa, pb) = (a.priority.unwrap_or(0), b.priority.unwrap_or(0));
        if pa != pb {
            return pa.cmp(&pb);
        }
        a.name
            .as_deref()
            .unwrap_or("")
            .cmp(b.name.as_deref().unwrap_or(""))
    });
    let tuples: Vec<Value> = sorted
        .iter()
        .map(|c| {
            Value::Array(vec![
                s(&c.id),
                s(&c.provider),
                c.priority.map_or(Value::Null, num),
                c.name.as_deref().map_or(Value::Null, s),
            ])
        })
        .collect();
    let mut parsed_queries: Vec<Value> = Vec::new();
    match field(map, "queries") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                let Some(query_map) = as_object(item) else {
                    return Ok(BAD_STATE.to_string());
                };
                let (Some(v), Some(fallback)) =
                    (get_string(query_map, "v"), get_int(query_map, "fallback"))
                else {
                    return Ok(BAD_STATE.to_string());
                };
                parsed_queries.push(num(parse_positive_int_query(&v, fallback)));
            }
        }
        Some(_) => return Ok(BAD_STATE.to_string()),
    }
    Ok(canonical(&obj(vec![
        ("eligible", Value::Array(eligible)),
        (
            "uniqueProviders",
            Value::Array(unique.into_iter().map(s).collect()),
        ),
        ("sorted", Value::Array(tuples)),
        ("parsedQueries", Value::Array(parsed_queries)),
    ])))
}

// ---------------------------------------------------------------------
// Suggested-models filters (internal/handlers/suggestedmodels.go):
// filterOpencodeFree and filterOpenRouterFree.
// ---------------------------------------------------------------------

fn suggested_model(id: &str, name: &str, context_length: Option<i64>) -> Value {
    let mut map = Map::new();
    map.insert("id".to_string(), s(id));
    map.insert("name".to_string(), s(name));
    if let Some(n) = context_length {
        map.insert("contextLength".to_string(), num(n));
    }
    Value::Object(map)
}

/// Port of `CoreSuggestedJSON`.
pub fn core_suggested_json(state: String) -> Result<String, String> {
    let Some(parsed) = parse_state(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    let Some(map) = as_object(&parsed) else {
        return Ok(BAD_STATE.to_string());
    };
    let mut models: Vec<Option<&Map<String, Value>>> = Vec::new();
    match field(map, "models") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                match item {
                    Value::Null => models.push(None),
                    Value::Object(m) => models.push(Some(m)),
                    _ => return Ok(BAD_STATE.to_string()),
                }
            }
        }
        Some(_) => return Ok(BAD_STATE.to_string()),
    }
    let get_str = |m: Option<&Map<String, Value>>, key: &str| -> String {
        m.and_then(|map| map.get(key))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    // filterOpencodeFree: "-free" suffix or a known free model
    // (pricing.KnownFreeModels), minus the dead list.
    let mut opencode: Vec<Value> = Vec::new();
    for m in &models {
        let id = get_str(*m, "id");
        if id.is_empty() || id == "deepseek-v4-flash-free" {
            continue;
        }
        if id.ends_with("-free") || id == "big-pickle" {
            opencode.push(suggested_model(&id, &id, None));
        }
    }
    // filterOpenRouterFree: context_length >= 200000 and zero
    // prompt/completion pricing strings, longest context first
    // (sort.Slice is unstable; equal lengths keep an unspecified
    // order in Go — the recorded inputs keep lengths distinct
    // where order matters, and Rust's stable sort is the
    // deterministic reading).
    let mut openrouter: Vec<Value> = Vec::new();
    for m in &models {
        let pricing = m
            .and_then(|map| map.get("pricing"))
            .and_then(Value::as_object);
        let Some(clen) = m
            .and_then(|map| map.get("context_length"))
            .and_then(Value::as_f64)
        else {
            continue;
        };
        if clen < 200000.0 {
            continue;
        }
        let price = |key: &str| {
            pricing
                .and_then(|p| p.get(key))
                .and_then(Value::as_str)
                .unwrap_or("")
        };
        if pricing.is_none() || price("prompt") != "0" || price("completion") != "0" {
            continue;
        }
        openrouter.push(suggested_model(
            &get_str(*m, "id"),
            &get_str(*m, "name"),
            Some(clen as i64),
        ));
    }
    openrouter.sort_by(|a, b| {
        let len = |v: &Value| v.get("contextLength").and_then(Value::as_i64).unwrap_or(0);
        len(b).cmp(&len(a))
    });
    let opencode = Value::Array(opencode);
    let openrouter = Value::Array(openrouter);
    Ok(canonical(&obj(vec![
        ("opencode", opencode.clone()),
        ("opencodeRaw", s(&go_marshal(&opencode))),
        ("openrouter", openrouter.clone()),
        ("openrouterRaw", s(&go_marshal(&openrouter))),
    ])))
}

// ---------------------------------------------------------------------
// Empty/read shapes: /api/keys entry, /api/provider-nodes,
// /api/notifications, version UpdateInfo, /health body.
// ---------------------------------------------------------------------

fn access_from_patterns(patterns: Option<&[String]>) -> Value {
    let patterns = patterns.unwrap_or(&[]);
    if patterns.is_empty() {
        return obj(vec![
            ("restricted", Value::Bool(false)),
            ("allow", Value::Array(vec![])),
        ]);
    }
    let allow: Vec<String> = patterns
        .iter()
        .filter_map(|pattern| {
            let entry = go_trim_space(pattern);
            if entry.is_empty() || entry.contains('*') {
                return None;
            }
            // providers.IsDenyEntry: leading '!'/'-' plus a term.
            let bytes = entry.as_bytes();
            if bytes.len() >= 2
                && (bytes[0] == b'!' || bytes[0] == b'-')
                && !go_trim_space(&entry[1..]).is_empty()
            {
                return None;
            }
            Some(entry.to_string())
        })
        .collect();
    if allow.len() != patterns.len() {
        return obj(vec![
            ("restricted", Value::Bool(true)),
            ("allow", Value::Array(vec![])),
        ]);
    }
    obj(vec![
        ("restricted", Value::Bool(true)),
        (
            "allow",
            Value::Array(allow.into_iter().map(Value::String).collect()),
        ),
    ])
}

fn update_info_value(map: Option<&Map<String, Value>>) -> Option<Value> {
    let mut out = Map::new();
    for key in [
        "currentVersion",
        "latestVersion",
        "downloadUrl",
        "releaseNotes",
        "goVersion",
        "os",
        "arch",
        "checkedAt",
    ] {
        // hasUpdate sits between latestVersion and downloadUrl.
        if key == "downloadUrl" {
            out.insert(
                "hasUpdate".to_string(),
                Value::Bool(get_bool(map, "hasUpdate")?),
            );
        }
        out.insert(key.to_string(), s(&get_string(map, key)?));
    }
    for key in ["sha256", "source"] {
        let value = get_string(map, key)?;
        if !value.is_empty() {
            out.insert(key.to_string(), s(&value));
        }
    }
    Some(Value::Object(out))
}

/// Port of `CoreShapesJSON`.
pub fn core_shapes_json(state: String) -> Result<String, String> {
    let Some(parsed) = parse_state(&state) else {
        return Ok(BAD_STATE.to_string());
    };
    let Some(map) = as_object(&parsed) else {
        return Ok(BAD_STATE.to_string());
    };
    let key_value = field(map, "key").cloned().unwrap_or(Value::Null);
    let Some(key_map) = as_object(&key_value) else {
        return Ok(BAD_STATE.to_string());
    };
    let (Some(privileged), Some(access_patterns), Some(used_tokens)) = (
        get_bool(map, "privileged"),
        get_string_slice(map, "accessPatterns"),
        get_int(map, "usedTokens"),
    ) else {
        return Ok(BAD_STATE.to_string());
    };
    // models.APIKey fields (entry fields plus validation-only).
    let (
        Some(id),
        Some(key),
        Some(name),
        Some(machine_id),
        Some(is_active),
        Some(created_at),
        Some(rate_rpm),
        Some(rate_tpm),
        Some(rate_concurrency),
        Some(rate_rph),
        Some(rate_rpd),
        Some(token_quota),
        Some(queue_timeout),
        Some(context_limit),
        Some(key_display),
        Some(expires_at),
        Some(last_used_at),
        Some(used_count),
        Some(metadata),
        Some(note),
        Some(plan_id),
        Some(limit_micros),
        Some(limit_tokens),
        Some(budget_period),
        Some(alert_pct),
        Some(hard_cutoff),
        Some(max_budget_session),
        Some(max_iterations),
        Some(require_session),
        Some(temp_increase),
        Some(temp_expiry),
    ) = (
        get_string(key_map, "id"),
        get_string(key_map, "key"),
        get_string_opt(key_map, "name"),
        get_string_opt(key_map, "machineId"),
        get_int(key_map, "isActive"),
        get_string(key_map, "createdAt"),
        get_int_opt(key_map, "rateLimitRpm"),
        get_int_opt(key_map, "rateLimitTpm"),
        get_int_opt(key_map, "rateLimitConcurrency"),
        get_int_opt(key_map, "rateLimitRph"),
        get_int_opt(key_map, "rateLimitRpd"),
        get_int_opt(key_map, "tokenQuota"),
        get_int_opt(key_map, "queueTimeoutMs"),
        get_int_opt(key_map, "contextLimit"),
        get_string_opt(key_map, "keyDisplay"),
        get_string_opt(key_map, "expiresAt"),
        get_string_opt(key_map, "lastUsedAt"),
        get_int_opt(key_map, "usedCount"),
        get_string_opt(key_map, "metadata"),
        get_string_opt(key_map, "note"),
        get_string_opt(key_map, "planId"),
        get_int(key_map, "limitMicros"),
        get_int(key_map, "limitTokens"),
        get_string(key_map, "budgetPeriod"),
        get_int(key_map, "alertPct"),
        get_bool(key_map, "hardCutoff"),
        get_int(key_map, "maxBudgetPerSession"),
        get_int(key_map, "maxIterations"),
        get_bool(key_map, "requireSessionID"),
        get_int(key_map, "tempBudgetIncreaseMicros"),
        get_string(key_map, "tempBudgetExpiry"),
    )
    else {
        return Ok(BAD_STATE.to_string());
    };
    if get_string_opt(key_map, "keyHash").is_none()
        || get_string_opt(key_map, "lookupHash").is_none()
        || get_string(key_map, "defaultTag").is_none()
    {
        return Ok(BAD_STATE.to_string());
    }
    let access = access_from_patterns(access_patterns.as_deref());
    let secret = if !privileged || key.starts_with("\u{0}argon2id:") {
        String::new()
    } else {
        key.clone()
    };
    let display = match key_display.as_deref().filter(|text| !text.is_empty()) {
        Some(text) => text.to_string(),
        None => mask_secret(&key),
    };
    let opt_string = |v: &Option<String>| v.as_deref().map_or(Value::Null, s);
    let entry = obj(vec![
        ("access", access.clone()),
        ("id", s(&id)),
        ("key", s(&secret)),
        ("keyDisplay", s(&display)),
        ("name", opt_string(&name)),
        ("machineId", opt_string(&machine_id)),
        ("isActive", num(is_active)),
        ("createdAt", s(&created_at)),
        ("rateLimitRpm", num(rate_rpm.unwrap_or(0))),
        ("rateLimitTpm", num(rate_tpm.unwrap_or(0))),
        ("rateLimitConcurrency", num(rate_concurrency.unwrap_or(0))),
        ("rateLimitRph", num(rate_rph.unwrap_or(0))),
        ("rateLimitRpd", num(rate_rpd.unwrap_or(0))),
        ("tokenQuota", num(token_quota.unwrap_or(0))),
        ("queueTimeoutMs", num(queue_timeout.unwrap_or(0))),
        ("limitMicros", num(limit_micros)),
        ("limitTokens", num(limit_tokens)),
        ("budgetPeriod", s(&budget_period)),
        ("alertPct", num(alert_pct)),
        ("hardCutoff", Value::Bool(hard_cutoff)),
        ("planId", s(plan_id.as_deref().unwrap_or(""))),
        ("maxBudgetPerSession", num(max_budget_session)),
        ("maxIterations", num(max_iterations)),
        ("requireSessionID", Value::Bool(require_session)),
        ("tempBudgetIncreaseMicros", num(temp_increase)),
        ("tempBudgetExpiry", s(&temp_expiry)),
        ("contextLimit", num(context_limit.unwrap_or(0))),
        ("expiresAt", s(expires_at.as_deref().unwrap_or(""))),
        ("lastUsedAt", s(last_used_at.as_deref().unwrap_or(""))),
        ("usedCount", num(used_count.unwrap_or(0))),
        ("metadata", s(metadata.as_deref().unwrap_or(""))),
        ("note", s(note.as_deref().unwrap_or(""))),
        ("usedTokens", num(used_tokens)),
    ]);
    // trustEvent: db.TrustEvent struct shape or null.
    let trust_value = field(map, "trustEvent").cloned().unwrap_or(Value::Null);
    let (trust_event, trust_raw) = if trust_value.is_null() {
        (Value::Null, Value::Null)
    } else {
        let Some(trust_map) = as_object(&trust_value) else {
            return Ok(BAD_STATE.to_string());
        };
        let (
            Some(tid),
            Some(kind),
            Some(level),
            Some(subject),
            Some(title),
            Some(detail),
            Some(tcreated),
            Some(read),
        ) = (
            get_int(trust_map, "id"),
            get_string(trust_map, "kind"),
            get_string(trust_map, "level"),
            get_string_opt(trust_map, "subject"),
            get_string(trust_map, "title"),
            get_string_opt(trust_map, "detail"),
            get_string(trust_map, "createdAt"),
            get_bool(trust_map, "read"),
        )
        else {
            return Ok(BAD_STATE.to_string());
        };
        let event = obj(vec![
            ("id", num(tid)),
            ("kind", s(&kind)),
            ("level", s(&level)),
            ("subject", opt_string(&subject)),
            ("title", s(&title)),
            ("detail", opt_string(&detail)),
            ("createdAt", s(&tcreated)),
            ("read", Value::Bool(read)),
        ]);
        let raw = s(&go_marshal(&event));
        (event, raw)
    };
    // updateInfo: synthetic from state or null; the cached shape
    // is GetCachedInfo with volatile fields normalized.
    let version_value = field(map, "updateInfo").cloned().unwrap_or(Value::Null);
    let (version, version_raw) = if version_value.is_null() {
        (Value::Null, Value::Null)
    } else {
        let Some(version_map) = as_object(&version_value) else {
            return Ok(BAD_STATE.to_string());
        };
        let Some(info) = update_info_value(version_map) else {
            return Ok(BAD_STATE.to_string());
        };
        let raw = s(&go_marshal(&info));
        (info, raw)
    };
    let cached = obj(vec![
        ("currentVersion", s("1.9.20-exp.9")),
        ("latestVersion", s("1.9.20-exp.9")),
        ("hasUpdate", Value::Bool(false)),
        ("downloadUrl", s("")),
        ("releaseNotes", s("")),
        ("goVersion", s("<goVersion>")),
        ("os", s("<os>")),
        ("arch", s("<arch>")),
        ("checkedAt", s("<checkedAt>")),
    ]);
    let health_raw = "{\"status\":\"ok\",\"stall\":{\"count\":0,\"maxMs\":0}}";
    Ok(canonical(&obj(vec![
        ("keysEmpty", Value::Array(vec![])),
        ("keyEntry", entry),
        ("keyAccessRaw", s(&go_marshal(&access))),
        ("providerNodes", obj(vec![("nodes", Value::Array(vec![]))])),
        (
            "notifications",
            obj(vec![("events", Value::Array(vec![])), ("unread", num(0))]),
        ),
        ("trustEvent", trust_event),
        ("trustEventRaw", trust_raw),
        ("version", version),
        ("versionRaw", version_raw),
        ("versionCached", cached.clone()),
        ("versionCachedRaw", s(&go_marshal(&cached))),
        (
            "health",
            obj(vec![
                ("status", s("ok")),
                ("stall", obj(vec![("count", num(0)), ("maxMs", num(0))])),
            ]),
        ),
        ("healthRaw", s(health_raw)),
    ])))
}
