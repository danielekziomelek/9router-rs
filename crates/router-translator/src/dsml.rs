//! Go `ExtractDSMLToolCalls` / `deepSeekStripDSML`
//! (`internal/translator/dsml.go` @ `82f140b`): DeepSeek-family
//! upstreams emit tool calls as inline DSML XML
//! (`<|DSML| invoke name="...">`) instead of structured
//! `tool_calls`. The non-streaming Anthropic lane strips the
//! markup from prose and promotes invokes to `tool_use` blocks.
//! decolua JS carries the same dialect in
//! `open-sse/translator/webTools.js:21` /
//! `deepseekWebTools.js:462` @ `44e0aa4`; Go's spelling set
//! (ASCII/full-width/double-vertical bars, one or two deep,
//! space-padded) wins.
//!
//! Hand matcher instead of a regex dependency: the patterns are
//! fixed-shape (`<` + marker + word), scanned leftmost like Go's
//! regexp. Streaming hold-back (split-tag probe across chunks)
//! is TR6; this is the completed-text lane.

use crate::value::Value;

/// One parsed DSML tool invocation. Go mints no id (`ID: ""`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DsmlToolRequest {
    pub name: String,
    pub arguments: String,
}

fn is_bar(c: char) -> bool {
    matches!(c, '｜' | '|' | '‖')
}

fn is_space(c: char) -> bool {
    // Go regexp `\s` = [\t\n\f\r ].
    matches!(c, '\t' | '\n' | '\u{c}' | '\r' | ' ')
}

/// All marker end offsets at `pos`, greediest first.
fn marker_ends(text: &str, pos: usize) -> Vec<usize> {
    let rest = &text[pos..];
    let mut bar_ends: Vec<usize> = Vec::new();
    for (i, c) in rest.char_indices() {
        if is_bar(c) && bar_ends.len() < 2 {
            bar_ends.push(i + c.len_utf8());
        } else {
            break;
        }
    }
    let mut out = Vec::new();
    for &bars_end in bar_ends.iter().rev() {
        let mut at = bars_end;
        while at < rest.len() && rest[at..].chars().next().is_some_and(is_space) {
            at += rest[at..].chars().next().map_or(1, char::len_utf8);
        }
        if !rest[at..].starts_with("DSML") {
            continue;
        }
        at += 4;
        while at < rest.len() && rest[at..].chars().next().is_some_and(is_space) {
            at += rest[at..].chars().next().map_or(1, char::len_utf8);
        }
        let mut scan = at;
        let mut ends = Vec::new();
        while ends.len() < 2 && scan < rest.len() {
            let Some(c) = rest[scan..].chars().next() else {
                break;
            };
            if !is_bar(c) {
                break;
            }
            scan += c.len_utf8();
            ends.push(scan);
        }
        for end in ends.into_iter().rev() {
            out.push(pos + end);
        }
    }
    out
}

fn has_marker(text: &str) -> bool {
    text.char_indices()
        .any(|(i, _)| !marker_ends(text, i).is_empty())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TagKind {
    InvokeOpen,
    InvokeClose,
    ParameterOpen,
    ParameterClose,
    AnyOpen,
    AnyClose,
}

/// Try to match a DSML tag pattern at `pos` (which must be `<`);
/// return offset just past the match.
fn match_tag_at(text: &str, pos: usize, kind: TagKind) -> Option<usize> {
    let rest = &text[pos..];
    if !rest.starts_with('<') {
        return None;
    }
    let mut at = pos + 1;
    let closing = matches!(
        kind,
        TagKind::InvokeClose | TagKind::ParameterClose | TagKind::AnyClose
    );
    if closing && text[at..].starts_with('/') {
        at += 1;
    } else if kind == TagKind::AnyClose {
        return None;
    }
    for marker_end in marker_ends(text, at) {
        let mut scan = marker_end;
        match kind {
            TagKind::AnyOpen | TagKind::AnyClose => return Some(scan),
            TagKind::InvokeOpen | TagKind::ParameterOpen => {
                while scan < text.len() && text[scan..].chars().next().is_some_and(is_space) {
                    scan += text[scan..].chars().next().map_or(1, char::len_utf8);
                }
                let word = if kind == TagKind::InvokeOpen {
                    "invoke"
                } else {
                    "parameter"
                };
                if text[scan..].starts_with(word) {
                    let after = scan + word.len();
                    // `\b`: next char is not a word char.
                    let boundary = text[after..]
                        .chars()
                        .next()
                        .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
                    if boundary {
                        return Some(after);
                    }
                }
            }
            TagKind::InvokeClose | TagKind::ParameterClose => {
                while scan < text.len() && text[scan..].chars().next().is_some_and(is_space) {
                    scan += text[scan..].chars().next().map_or(1, char::len_utf8);
                }
                let word = if kind == TagKind::InvokeClose {
                    "invoke"
                } else {
                    "parameter"
                };
                if text[scan..].starts_with(word) {
                    let mut after = scan + word.len();
                    while after < text.len() && text[after..].chars().next().is_some_and(is_space) {
                        after += text[after..].chars().next().map_or(1, char::len_utf8);
                    }
                    if text[after..].starts_with('>') {
                        return Some(after + 1);
                    }
                }
            }
        }
    }
    None
}

/// Leftmost match of `kind` in `text`, as `(start, end)`.
fn find_tag(text: &str, kind: TagKind) -> Option<(usize, usize)> {
    for (i, c) in text.char_indices() {
        if c == '<'
            && let Some(end) = match_tag_at(text, i, kind)
        {
            return Some((i, end));
        }
    }
    None
}

/// Every invoke element verbatim, including its tags.
fn dsml_invokes(text: &str) -> Vec<String> {
    let mut invokes = Vec::new();
    let mut rest = text;
    loop {
        let Some((open_at, _)) = find_tag(rest, TagKind::InvokeOpen) else {
            return invokes;
        };
        rest = &rest[open_at..];
        let Some(open_end) = rest.find('>') else {
            return invokes;
        };
        let head = &rest[..=open_end];
        let after_head = &rest[open_end + 1..];
        let Some((_, close_end)) = find_tag(after_head, TagKind::InvokeClose) else {
            return invokes;
        };
        invokes.push(format!("{head}{}", &after_head[..close_end]));
        rest = &after_head[close_end..];
    }
}

fn is_attr_break(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

/// One quoted attribute value, matched as a whole attribute.
fn dsml_attribute(attributes: &str, key: &str) -> String {
    let marker = format!("{key}=");
    let mut rest = attributes;
    loop {
        let Some(at) = rest.find(&marker) else {
            return String::new();
        };
        let whole = at == 0 || is_attr_break(rest.as_bytes()[at - 1]);
        rest = &rest[at + marker.len()..];
        if !whole {
            continue;
        }
        let Some(quote) = rest.chars().next() else {
            return String::new();
        };
        if quote != '"' && quote != '\'' {
            return String::new();
        }
        let Some((value, _)) = rest[1..].split_once(quote) else {
            return String::new();
        };
        return value.to_string();
    }
}

fn json_quote(s: &str) -> String {
    Value::String(s.to_string()).to_json_string()
}

/// JSON arguments object from parameter elements, sorted by name.
fn dsml_arguments(body: &str) -> String {
    let params = dsml_parameters(body);
    let mut names: Vec<&String> = params.iter().map(|(n, _)| n).collect();
    names.sort();
    let mut out = String::from("{");
    for (i, name) in names.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&json_quote(name));
        out.push(':');
        let value = params
            .iter()
            .find(|(n, _)| n == *name)
            .map_or("", |(_, v)| v.as_str());
        out.push_str(&json_quote(value.trim()));
    }
    out.push('}');
    out
}

/// Every parameter element's body, keyed by name (last wins).
fn dsml_parameters(body: &str) -> Vec<(String, String)> {
    let mut params: Vec<(String, String)> = Vec::new();
    let mut rest = body;
    loop {
        let Some((_, open_match_end)) = find_tag(rest, TagKind::ParameterOpen) else {
            return params;
        };
        rest = &rest[open_match_end..];
        let Some(open_end) = rest.find('>') else {
            return params;
        };
        let attributes = &rest[..open_end];
        let after = &rest[open_end + 1..];
        let Some((close_at, close_end)) = find_tag(after, TagKind::ParameterClose) else {
            return params;
        };
        let name = dsml_attribute(attributes, "name");
        if !name.is_empty() {
            if let Some(slot) = params.iter_mut().find(|(n, _)| *n == name) {
                slot.1 = after[..close_at].to_string();
            } else {
                params.push((name, after[..close_at].to_string()));
            }
        }
        rest = &after[close_end..];
    }
}

fn parse_dsml_invoke(invoke: &str) -> Option<DsmlToolRequest> {
    let (attributes, body) = invoke.split_once('>')?;
    let name = dsml_attribute(attributes, "name");
    if name.is_empty() {
        return None;
    }
    Some(DsmlToolRequest {
        name,
        arguments: dsml_arguments(body),
    })
}

/// Go `ExtractDSMLToolCalls` with no declared-name filter (the
/// Anthropic lane passes `nil`): prose with all DSML markup
/// stripped, plus every parsed invoke.
#[must_use]
pub fn extract_dsml_tool_calls(text: &str) -> (String, Vec<DsmlToolRequest>) {
    let invokes = dsml_invokes(text);
    if invokes.is_empty() {
        return (strip_dsml(text), Vec::new());
    }
    let calls = invokes
        .iter()
        .filter_map(|invoke| parse_dsml_invoke(invoke))
        .collect();
    (strip_dsml(text), calls)
}

/// Go `deepSeekStripDSML`: remove every DSML element; text with
/// no marker passes untouched (no trim).
#[must_use]
pub fn strip_dsml(text: &str) -> String {
    if !has_marker(text) {
        return text.to_string();
    }
    let mut scrubber = Scrubber { depth: 0 };
    let (clean, _) = scrubber.scrub(text);
    clean.trim().to_string()
}

/// Byte offset of the first DSML open marker (`dsmlAnyOpen`:
/// `<` + marker), if any. The stream lane buffers from here.
pub(crate) fn any_open_index(text: &str) -> Option<usize> {
    find_tag(text, TagKind::AnyOpen).map(|(start, _)| start)
}

/// Go `dsmlStreamSplit` (`response_blocks.go` @ `82f140b`): split
/// into (safe-to-stream, held-back tail). Only a trailing `<`
/// that could still begin a DSML tag in the next chunk is held.
pub(crate) fn stream_split(buf: &str) -> (&str, &str) {
    let Some(lt) = buf.rfind('<') else {
        return (buf, "");
    };
    if tag_prefix(&buf[lt..]) {
        (&buf[..lt], &buf[lt..])
    } else {
        (buf, "")
    }
}

struct Scrubber {
    depth: i64,
}

impl Scrubber {
    /// Consume as much of `tail` as is decidable; return the clean
    /// text and bytes consumed. Go `dsmlScrubber.scrub`.
    fn scrub(&mut self, tail: &str) -> (String, usize) {
        let mut out = String::new();
        let mut off = 0;
        while off < tail.len() {
            if self.depth > 0 {
                let Some(tag) = next_dsml_tag(&tail[off..]) else {
                    return (out, off);
                };
                off += tag.end;
                self.depth += tag.open_delta;
                if self.depth < 0 {
                    self.depth = 0;
                }
                continue;
            }
            let open_at = find_tag(&tail[off..], TagKind::AnyOpen);
            let close_at = find_tag(&tail[off..], TagKind::AnyClose);
            let at = match (open_at, close_at) {
                (Some(o), Some(c)) => Some(if o.0 < c.0 { o } else { c }),
                (Some(o), None) => Some(o),
                (None, Some(c)) => Some(c),
                (None, None) => None,
            };
            let Some((start, _)) = at else {
                if let Some(cut) = tag_prefix_cut(&tail[off..]) {
                    return (out, off + cut);
                }
                out.push_str(&tail[off..]);
                return (out, tail.len());
            };
            out.push_str(&tail[off..off + start]);
            off += start;
            let Some(tag) = next_dsml_tag(&tail[off..]) else {
                return (out, off);
            };
            if tag.open_delta > 0 {
                self.depth = 1;
            }
            off += tag.end;
        }
        (out, off)
    }
}

fn tag_prefix_cut(s: &str) -> Option<usize> {
    s.char_indices()
        .rev()
        .find(|(i, c)| *c == '<' && tag_prefix(&s[*i..]))
        .map(|(i, _)| i)
}

/// Could `s` be the start of a DSML tag, split at a boundary?
/// Go `dsmlTagPrefix` (ASCII/full-width bars only — no `‖`).
fn tag_prefix(s: &str) -> bool {
    let Some(mut rest) = s.strip_prefix('<') else {
        return false;
    };
    let mut bars = 0;
    while bars < 2 && !rest.is_empty() && (rest.starts_with('|') || rest.starts_with('｜')) {
        rest = if let Some(r) = rest.strip_prefix('|') {
            r
        } else {
            &rest['｜'.len_utf8()..]
        };
        bars += 1;
    }
    if bars == 0 && !rest.is_empty() {
        return false;
    }
    rest = trim_dsml_space(rest, 4);
    let dsml = "DSML";
    // Go compares bytes; a multibyte remainder must not slice.
    let n = rest.len().min(dsml.len());
    if n > 0 && rest.as_bytes()[..n] != dsml.as_bytes()[..n] {
        return false;
    }
    rest = &rest[n..];
    if n < dsml.len() {
        return true;
    }
    rest = trim_dsml_space(rest, 4);
    let mut bars = 0;
    while bars < 2 && !rest.is_empty() && (rest.starts_with('|') || rest.starts_with('｜')) {
        rest = if let Some(r) = rest.strip_prefix('|') {
            r
        } else {
            &rest['｜'.len_utf8()..]
        };
        bars += 1;
    }
    rest.is_empty()
}

fn trim_dsml_space(s: &str, max: usize) -> &str {
    // Go `trimDSMLSpace`: space/tab/newline/CR only (no form feed,
    // unlike the regexp `\s` in `is_space`).
    let mut rest = s;
    let mut n = 0;
    while n < max
        && rest
            .chars()
            .next()
            .is_some_and(|c| matches!(c, ' ' | '\t' | '\n' | '\r'))
    {
        rest = &rest[1..];
        n += 1;
    }
    rest
}

struct DsmlTag {
    open_delta: i64,
    end: usize,
}

/// Next complete DSML tag — open or close — in `text`.
fn next_dsml_tag(text: &str) -> Option<DsmlTag> {
    let open = find_tag(text, TagKind::AnyOpen);
    let close = find_tag(text, TagKind::AnyClose);
    let start = match (open, close) {
        (Some(o), Some(c)) => o.0.min(c.0),
        (Some(o), None) => o.0,
        (None, Some(c)) => c.0,
        (None, None) => return None,
    };
    let tag_end = text[start..].find('>')?;
    let open_delta = if text[start + 1..].starts_with('/') {
        -1
    } else {
        1
    };
    Some(DsmlTag {
        open_delta,
        end: start + tag_end + 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_basic() {
        let text = "hi <|DSML| invoke name=\"Bash\"><|DSML| parameter name=\"command\" string=\"true\">ls</|DSML| parameter></|DSML| invoke> bye";
        let (prose, calls) = extract_dsml_tool_calls(text);
        assert_eq!(prose, "hi  bye");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "Bash");
        assert_eq!(calls[0].arguments, "{\"command\":\"ls\"}");
    }

    #[test]
    fn no_marker_untouched() {
        assert_eq!(strip_dsml("  plain  "), "  plain  ");
    }
}
