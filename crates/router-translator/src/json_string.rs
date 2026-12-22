//! JSON string encoding and UTF-16 helpers.
//!
//! Ported from bansos-router-go `internal/jsonv` (`AppendString`,
//! `Units`, `SliceText`) under rust-anything: 208/208 recorded cases
//! exact, gate passed, 316/316 fuzz cases match
//! (`porting/README.md`).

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
}
