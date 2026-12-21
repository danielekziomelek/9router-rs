//! JSON string encoding and UTF-16 helpers.
//!
//! Ported from bansos-router-go `internal/jsonv` (`AppendString`,
//! `Units`, `SliceText`) under rust-anything: 208/208 recorded cases
//! exact, gate passed, 316/316 fuzz cases match
//! (`porting/units/jsonv`).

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

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(s: &str) -> String {
        let mut dst = Vec::new();
        append_json_string(&mut dst, s);
        String::from_utf8(dst).expect("valid utf8")
    }

    #[test]
    fn env_block_stays_unescaped() {
        assert_eq!(encoded("<env>\n</env>"), "\"<env>\\n</env>\"");
        assert_eq!(encoded("a&b<c>d"), "\"a&b<c>d\"");
    }

    #[test]
    fn escapes_match_go_encoding_json() {
        assert_eq!(
            encoded("q\"\\\u{0008}\u{000c}\u{0001}"),
            "\"q\\\"\\\\\\b\\f\\u0001\""
        );
        assert_eq!(encoded("\u{2028}\u{2029}"), "\"\\u2028\\u2029\"");
    }

    #[test]
    fn utf16_round_trip_and_clamps() {
        let units = utf16_units("a😀b");
        assert_eq!(units.len(), 4);
        assert_eq!(slice_utf16(&units, 1, 3).expect("slice"), "😀");
        assert_eq!(slice_utf16(&units, -5, 99).expect("clamp"), "a😀b");
        assert_eq!(slice_utf16(&units, 3, 1).expect("collapse"), "");
        assert!(slice_utf16(&units, 0, -1).is_err());
    }
}
