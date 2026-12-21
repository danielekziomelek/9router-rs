//! The Rust port of `internal/jsonv/` (bansos-router-go).
//!
//! Only the exports rust-anything can bridge are here: `AppendString`,
//! `Units`, `SliceText`. The rest of jsonv (`Value`, `Parse`, …) uses
//! unexported fields JSON cannot carry and stays in Go for this unit;
//! it lands as native Rust types in `router-translator`, checked by the
//! units that consume it.

#![forbid(unsafe_code)]

fn hex_digit(n: u8) -> u8 {
    if n < 10 { b'0' + n } else { b'a' + n - 10 }
}

/// Port of `AppendString` (`internal/jsonv/jsonv.go:187`): appends `s`
/// as a JSON string, `encoding/json` with `SetEscapeHTML(false)` —
/// escapes `"`, `\`, `\n`, `\r`, `\t`, `\b`, `\f`, other controls as
/// `\u00XX`, and U+2028/U+2029. Everything else, including `<`, `>`
/// and `&`, goes out raw: the Zen gate fingerprints that.
pub fn append_string(dst: Vec<i64>, s: String) -> Result<Vec<i64>, String> {
    let mut out: Vec<u8> = dst.iter().map(|&b| b as u8).collect();
    out.push(b'"');
    for ch in s.chars() {
        match ch {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\u{0008}' => out.extend_from_slice(b"\\b"),
            '\u{000c}' => out.extend_from_slice(b"\\f"),
            '\u{2028}' => out.extend_from_slice(b"\\u2028"),
            '\u{2029}' => out.extend_from_slice(b"\\u2029"),
            c if (c as u32) < 0x20 => {
                let b = c as u8;
                out.extend_from_slice(&[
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
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
    Ok(out.into_iter().map(i64::from).collect())
}

/// Port of `Units` (`internal/jsonv/jsonv.go:334`): UTF-16 code units,
/// matching JS string indexing.
pub fn units(s: String) -> Result<Vec<i64>, String> {
    Ok(s.encode_utf16().map(i64::from).collect())
}

/// Port of `SliceText` (`internal/jsonv/jsonv.go:336`): clamps like the
/// Go original — including its panic when `end` is negative, surfaced
/// here as the same error message.
pub fn slice_text(units: Vec<i64>, start: i64, end: i64) -> Result<String, String> {
    let len = units.len() as i64;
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
    let slice: Vec<u16> = units[start as usize..end as usize]
        .iter()
        .map(|&u| u as u16)
        .collect();
    Ok(String::from_utf16_lossy(&slice))
}
