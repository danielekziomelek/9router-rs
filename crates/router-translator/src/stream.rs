//! Stream translation: chat chunks <-> Anthropic/Responses SSE,
//! Responses SSE -> chat chunks, the injected-tool-call chat filter,
//! and SSE framing helpers. Translator sub-unit B (with
//! [`crate::anthropic`]).
//!
//! Ported from [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
//! `internal/protocols` (`AnthropicEncoder`, `ResponsesEncoder`,
//! `ChatStreamDecoder`, `ChatToolCallFilter`, `SseData`/`SseEvent`/
//! `SseDone`, `RenderResponsesEvent`, `FrameData`, and the
//! `ReadSSE` frame splitter) under rust-anything
//! (`porting/README.md`). Contract adaptations match
//! the Go original: the model is fixed at construction, `start`
//! emits the opening frames explicitly (`push`/`finish` auto-start),
//! and `finish` is idempotent and terminal. Tool calls to tools the
//! caller never declared are held back and bridged at `finish`.
//! Minted ids and `created`/`created_at` stamps are nondeterministic
//! in the original; recording normalized them to placeholders
//! preserving distinctness.

use std::collections::{HashMap, HashSet};

use router_core::pricing::{PricingSeed, TokenCounts};

use crate::anthropic::{cost_members, map_stop};
use crate::caller_tools::{CallerTools, TranslatedCall};
use crate::ordered::format_go_float;
use crate::responses::{
    as_str, base36_of, base36_rand, coalesce, get, go_int64, is_arr, is_num, is_obj, is_undef,
    items, js_stringify, mem, members, next_resp_seq, now_base36, now_milli, num_val, obj,
    parse_json, str_or, str_val, truthy, with,
};
use crate::value::Value;

// ---------- shared helpers ----------

fn int_num(v: &Value) -> i64 {
    go_int64(num_val(v))
}

fn first_choice(chunk: &Value) -> Option<Value> {
    let choices = get(chunk, "choices");
    if !is_arr(&choices) || items(&choices).is_empty() {
        return None;
    }
    let choice = items(&choices)[0].clone();
    truthy(&choice).then_some(choice)
}

fn choice_delta(choice: &Value) -> Value {
    coalesce(get(choice, "delta"), obj(Vec::new()))
}

fn apply_usage(chunk: &Value, input: &mut i64, output: &mut i64, saw: &mut bool) {
    let usage = get(chunk, "usage");
    if !truthy(&usage) {
        return;
    }
    if is_num(&get(&usage, "prompt_tokens")) {
        *input = int_num(&get(&usage, "prompt_tokens"));
        *saw = true;
    }
    if is_num(&get(&usage, "completion_tokens")) {
        *output = int_num(&get(&usage, "completion_tokens"));
        *saw = true;
    }
}

fn usage_int(usage: &Value, key: &str) -> i64 {
    let v = get(usage, key);
    if is_num(&v) { int_num(&v) } else { 0 }
}

fn usage_bool(usage: &Value, key: &str) -> Option<bool> {
    match get(usage, key) {
        Value::Bool(b) => Some(b),
        _ => None,
    }
}

/// Go `toResponsesUsage` (`responses_toolcall.go`) + `cacheWriteSource`
/// / `cacheCreationInPrompt` / `normalizeResponsesContextUsage`
/// (`cache_write.go`) @ `82f140b`: chat usage -> Responses usage with
/// cached/reasoning details and the cache-write fold. Field order and
/// the zero-valued `prompt_tokens`/`completion_tokens`/`cached_tokens`
/// /`cache_read_input_tokens` members mirror Go's `encoding/json/v2`
/// marshal of `ResponsesUsage` (its `omitempty` tags do not drop
/// zeros there), as recorded from the real Go function.
/// Go `cacheWriteSource` + `cacheCreationInPrompt`: resolve the
/// cache-write count and its inclusion marker from every container
/// shape. Returns `(creation, in_prompt)`.
fn cache_write(
    source: &Value,
    prompt_details: &Value,
    input_details: &Value,
) -> (i64, Option<bool>) {
    // cacheWriteSource: flat, then named nested (prompt before
    // input), then alias nested, then flat alias; zeros are absent.
    let nonzero = |v: i64| (v != 0).then_some(v);
    let flat = nonzero(usage_int(source, "cache_creation_input_tokens"));
    let mut named = None;
    let mut alias = None;
    let mut nested_alias = false;
    let mut in_prompt = None;
    if is_obj(prompt_details) {
        named = nonzero(usage_int(prompt_details, "cache_creation_tokens"))
            .or_else(|| nonzero(usage_int(prompt_details, "cache_creation_input_tokens")));
        if let Some(v) = nonzero(usage_int(prompt_details, "cache_write_tokens")) {
            alias = Some(v);
            nested_alias = true;
        }
        in_prompt = usage_bool(prompt_details, "cache_creation_in_prompt");
    }
    if is_obj(input_details) {
        named = named
            .or_else(|| nonzero(usage_int(input_details, "cache_creation_tokens")))
            .or_else(|| nonzero(usage_int(input_details, "cache_creation_input_tokens")));
        if in_prompt.is_none() {
            in_prompt = usage_bool(input_details, "cache_creation_in_prompt");
        }
        if alias.is_none()
            && let Some(v) = nonzero(usage_int(input_details, "cache_write_tokens"))
        {
            alias = Some(v);
            nested_alias = true;
        }
    }
    if alias.is_none() {
        alias = nonzero(usage_int(source, "cache_write_tokens"));
    }
    let creation = flat.or(named).or(alias).unwrap_or(0);
    // cacheCreationInPrompt: explicit marker wins; a flat/named write
    // states no contract; only a nested alias implies inclusive.
    let in_prompt = if in_prompt.is_some() {
        in_prompt
    } else if flat.is_some() || named.is_some() {
        None
    } else if nested_alias {
        Some(true)
    } else {
        None
    };
    (creation, in_prompt)
}

pub(crate) fn responses_usage(input: i64, output: i64, source: &Value) -> Value {
    let prompt_details = get(source, "prompt_tokens_details");
    let input_details = get(source, "input_tokens_details");
    // GetCachedTokens: flat wins, then prompt details; the
    // input-details cached count is not read.
    let mut cached = usage_int(source, "cached_tokens");
    if cached <= 0 {
        cached = if is_obj(&prompt_details) {
            usage_int(&prompt_details, "cached_tokens")
        } else {
            0
        };
        if cached <= 0 {
            cached = 0;
        }
    }
    let (creation, mut in_prompt) = cache_write(source, &prompt_details, &input_details);
    let mut input = input;
    let mut total = input.wrapping_add(output);
    // normalizeResponsesContextUsage: fold an excluded write into
    // the context size exactly once.
    if (cached > 0 || creation != 0) && in_prompt == Some(false) && creation > 0 && input > 0 {
        input = input.wrapping_add(creation);
        total = total.wrapping_add(creation);
        in_prompt = Some(true);
    }
    let mut usage = obj(vec![
        mem("input_tokens", Value::from(input)),
        mem("output_tokens", Value::from(output)),
        mem("total_tokens", Value::from(total)),
        mem("prompt_tokens", Value::from(0_i64)),
        mem("completion_tokens", Value::from(0_i64)),
    ]);
    if cached > 0 || creation != 0 {
        let mut details = obj(vec![
            mem("cached_tokens", Value::from(cached)),
            mem("cache_creation_tokens", Value::from(creation)),
            mem("cache_write_tokens", Value::from(0_i64)),
        ]);
        // Go sets the marker only beside a nonzero write.
        if creation != 0
            && let Some(b) = in_prompt
        {
            details = details.with("cache_creation_in_prompt", Value::Bool(b));
        }
        details = details
            .with(
                "cache_creation_5m_input_tokens",
                Value::from(usage_int(source, "cache_creation_5m_input_tokens")),
            )
            .with(
                "cache_creation_1h_input_tokens",
                Value::from(usage_int(source, "cache_creation_1h_input_tokens")),
            );
        usage = usage.with("input_tokens_details", details);
    }
    let completion_details = get(source, "completion_tokens_details");
    let reasoning = if is_obj(&completion_details) {
        usage_int(&completion_details, "reasoning_tokens")
    } else {
        0
    };
    if reasoning > 0 {
        usage = usage.with(
            "output_tokens_details",
            obj(vec![mem("reasoning_tokens", Value::from(reasoning))]),
        );
    }
    usage
        .with("cached_tokens", Value::from(0_i64))
        .with("cache_read_input_tokens", Value::from(0_i64))
}

fn sse_event_frame(event: &str, data: &Value) -> String {
    sse_event(event, data)
}

fn responses_event_frame(type_: &str, data: &Value) -> String {
    render_responses_event(type_, data)
}

// ---------- SSE framing helpers ----------

/// `event: <event>\ndata: <json>\n\n`.
#[must_use]
pub fn sse_event(event: &str, data: &Value) -> String {
    format!("event: {event}\ndata: {}\n\n", js_stringify(data))
}

/// Render a Responses SSE event: payload `{type, ...data}` with JS
/// object key order (integer-like keys first, ascending, then
/// insertion order; a data `type` keeps first position with the new
/// value).
#[must_use]
pub fn render_responses_event(type_: &str, data: &Value) -> String {
    let mut int_members: Vec<(String, Value)> = Vec::new();
    let mut other_members: Vec<(String, Value)> = Vec::new();
    let mut add = |k: String, v: Value| {
        if let Ok(n) = k.parse::<i64>()
            && n >= 0
            && n.to_string() == k
        {
            int_members.push((k, v));
        } else {
            other_members.push((k, v));
        }
    };
    if is_obj(data) {
        for (k, v) in members(data) {
            add(k, v);
        }
    }
    if is_arr(data) {
        for (i, item) in items(data).into_iter().enumerate() {
            add(i.to_string(), item);
        }
    }
    if let Some(s) = as_str(data) {
        for (i, r) in s.chars().enumerate() {
            add(i.to_string(), str_val(&r.to_string()));
        }
    }
    // Stable ascending sort, as the original's bubble sort.
    int_members.sort_by_key(|(k, _)| k.parse::<i64>().unwrap_or(0));
    let mut payload = obj(int_members);
    payload = with(&payload, "type", str_val(type_));
    for (k, v) in other_members {
        payload = with(&payload, &k, v);
    }
    format!("event: {type_}\ndata: {}\n\n", js_stringify(&payload))
}

const FRAME_TERMINATORS: [&[u8]; 4] = [b"\r\n\r\n", b"\n\r\n", b"\r\n\n", b"\n\n"];

fn normalize_crlf(s: &str) -> String {
    s.replace("\r\n", "\n")
}

/// Cut the first blank-line-terminated frame off `buf`.
fn split_frame(buf: &[u8]) -> Option<(String, usize)> {
    let mut best: Option<(usize, usize)> = None;
    for term in FRAME_TERMINATORS {
        if buf.len() < term.len() {
            continue;
        }
        if let Some(idx) = buf.windows(term.len()).position(|window| window == term)
            && best.is_none_or(|(b, bl)| idx < b || (idx == b && term.len() > bl))
        {
            best = Some((idx, term.len()));
        }
    }
    let (idx, len) = best?;
    let end = idx + len;
    Some((normalize_crlf(&String::from_utf8_lossy(&buf[..end])), end))
}

/// Incremental SSE frame splitter (the original's `ReadSSE` over a
/// reader): frames are normalized to `\n` line endings and include
/// the terminating blank line, across arbitrary chunk boundaries.
/// Invalid UTF-8 is lossy-converted where Go keeps the raw bytes
/// (named gap; JSON payloads are UTF-8 by construction).
#[derive(Debug, Default)]
pub struct SseFrameSplitter {
    buf: Vec<u8>,
}

impl SseFrameSplitter {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one chunk; returns the complete frames it finished.
    pub fn push(&mut self, chunk: &str) -> Vec<String> {
        self.push_bytes(chunk.as_bytes())
    }

    /// [`SseFrameSplitter::push`] over raw bytes.
    pub fn push_bytes(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut frames = Vec::new();
        while let Some((frame, end)) = split_frame(&self.buf) {
            self.buf.drain(..end);
            frames.push(frame);
        }
        frames
    }

    /// End of stream: the final partial frame without its blank
    /// line, delivered as-is, or `None` when nothing is buffered.
    pub fn finish(&mut self) -> Option<String> {
        if self.buf.is_empty() {
            return None;
        }
        let rest = normalize_crlf(&String::from_utf8_lossy(&self.buf));
        self.buf.clear();
        Some(rest)
    }
}

/// Extract the joined `data:` payload of one SSE frame (comment
/// lines skipped, one leading space stripped, multiple data lines
/// joined with `\n`). `None` when the frame carries no data lines.
/// A bare payload with no field lines is returned as itself.
#[must_use]
pub fn frame_data(frame: &str) -> Option<String> {
    frame_payloads(frame).into_iter().next()
}

/// One payload per SSE event in `frame`: data lines accumulate until
/// a blank line; a trailing accumulation flushes at the end. Input
/// with no `data:` lines at all is a single bare payload.
fn frame_payloads(frame: &str) -> Vec<String> {
    let normalized = normalize_crlf(frame);
    let mut payloads: Vec<String> = Vec::new();
    let mut data_lines: Vec<String> = Vec::new();
    let mut saw_data = false;
    let mut saw_sse_field = false;
    for line in normalized.split('\n') {
        if line.is_empty() {
            if !data_lines.is_empty() {
                payloads.push(data_lines.join("\n"));
                data_lines.clear();
            }
            continue;
        }
        if line.starts_with(':') {
            saw_sse_field = true;
            continue;
        }
        let (field, value) = match line.find(':') {
            Some(colon) => (
                &line[..colon],
                line[colon + 1..]
                    .strip_prefix(' ')
                    .unwrap_or(&line[colon + 1..]),
            ),
            None => (line, ""),
        };
        match field {
            "data" => {
                saw_data = true;
                saw_sse_field = true;
                data_lines.push(value.to_string());
            }
            "event" | "id" | "retry" => saw_sse_field = true,
            _ => {}
        }
    }
    if !data_lines.is_empty() {
        payloads.push(data_lines.join("\n"));
    }
    if !saw_data && !saw_sse_field {
        let trimmed = frame.trim_matches(|c: char| c.is_whitespace());
        if !trimmed.is_empty() {
            return vec![trimmed.to_string()];
        }
        return Vec::new();
    }
    payloads
}

/// Go `maxPendingJSON` (`usage.go:67` @`82f140b`): a single held
/// split-JSON fragment is capped at `1 MiB`.
pub const MAX_PENDING_JSON: usize = 1 << 20;

/// Outcome of feeding one SSE `data:` payload to
/// [`PendingJsonRejoiner`].
#[derive(Debug, PartialEq, Eq)]
pub enum PendingJson {
    /// A complete payload, ready to parse.
    Complete(String),
    /// Truncated JSON prefix held for its continuation (Go
    /// `pendingJSON`): emit nothing for this frame.
    Held,
    /// Named failure: malformed (not a truncated prefix) or the
    /// held fragment reached [`MAX_PENDING_JSON`]. The fragment is
    /// dropped; the caller skips the frame. Go returns an unmarshal
    /// error here; the handler lanes skip-and-continue, so the
    /// failure is named in the variant instead of silent.
    Dropped(&'static str),
}

/// Split-JSON SSE rejoin (Go `pendingJSON`,
/// `response_stream.go:68-92` @`82f140b`): some upstreams split one
/// JSON object across multiple SSE events. A payload that fails to
/// parse as a truncated prefix is held and prepended to the next
/// payload; a malformed payload or one at/over the cap is dropped
/// with a named reason. One rejoiner per stream (Go keys by
/// session; the encoder lanes are already per-request).
#[derive(Debug, Default)]
pub struct PendingJsonRejoiner {
    pending: String,
}

impl PendingJsonRejoiner {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, data: &str) -> PendingJson {
        let joined = if self.pending.is_empty() {
            data.to_string()
        } else {
            let mut j = std::mem::take(&mut self.pending);
            j.push_str(data);
            j
        };
        if Value::parse(&joined).is_ok() {
            return PendingJson::Complete(joined);
        }
        if !is_truncated_json_prefix(&joined) {
            return PendingJson::Dropped("malformed stream chunk JSON");
        }
        if joined.len() >= MAX_PENDING_JSON {
            return PendingJson::Dropped("split-JSON fragment exceeded `1 MiB` cap");
        }
        self.pending = joined;
        PendingJson::Held
    }

    /// End of stream with a fragment still held: named failure,
    /// fragment dropped (Go prunes it stale; nothing is emitted).
    pub fn finish(&mut self) -> Option<&'static str> {
        if self.pending.is_empty() {
            None
        } else {
            self.pending.clear();
            Some("split-JSON fragment never completed")
        }
    }
}

/// Whether `text` is a valid JSON prefix cut mid-value (Go
/// `isTruncatedJSON`: "unexpected end of JSON input"), as opposed
/// to malformed data. Structural scan: bracket stack, string and
/// escape state, partial `true`/`false`/`null` literals. A complete
/// value, a bracket mismatch, or an invalid token is not truncated.
#[must_use]
pub fn is_truncated_json_prefix(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut stack: Vec<u8> = Vec::new();
    let mut i = 0;
    let mut saw_value = false;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\n' | b'\r' | b':' | b',' => i += 1,
            b'{' | b'[' => {
                stack.push(bytes[i]);
                saw_value = true;
                i += 1;
            }
            b'}' | b']' => {
                let want = if bytes[i] == b'}' { b'{' } else { b'[' };
                if stack.pop() != Some(want) {
                    return false;
                }
                i += 1;
            }
            b'"' => {
                saw_value = true;
                i += 1;
                let mut closed = false;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => i += 2,
                        b'"' => {
                            closed = true;
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
                if !closed {
                    return true; // cut mid-string
                }
            }
            b't' | b'f' | b'n' => {
                saw_value = true;
                let lit: &[u8] = match bytes[i] {
                    b't' => b"true",
                    b'f' => b"false",
                    _ => b"null",
                };
                let rest = &bytes[i..];
                if rest.len() < lit.len() {
                    return lit.starts_with(rest);
                }
                if !rest.starts_with(lit) {
                    return false;
                }
                i += lit.len();
            }
            b'-' | b'0'..=b'9' => {
                saw_value = true;
                while i < bytes.len()
                    && matches!(bytes[i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                {
                    i += 1;
                }
            }
            _ => return false,
        }
    }
    saw_value && !stack.is_empty()
}

/// Buffered-sanitize bounds (Pax should-fix, DoS-shaped): tool
/// argument fragments are buffered whole until `finish`, so one
/// tool, all parallel tools, and the DSML buffer are each capped.
/// Overflow is a named terminal failure (error frame at `finish`),
/// never silent truncation of args a client would execute.
pub const MAX_TOOL_ARG_BYTES: usize = 1 << 20;
pub const MAX_TOTAL_ARG_BYTES: usize = 4 << 20;
pub const MAX_DSML_BUFFER_BYTES: usize = 1 << 20;

// ---------- Anthropic stream encoder ----------

struct AnthTool {
    dropped: bool,
    id: Value,
    /// Emitted (uncloaked) name: `proxy_` prefix and `_ide`
    /// suffix stripped, Go `UncloakToolName` with no tool map.
    name: String,
    /// Name as it arrived, for caller-tools bridge lookup.
    raw_name: String,
    has_translate: bool,
    /// Content-block index for a visible tool; -1 while dropped
    /// (bridged calls mint theirs at `finish`).
    block_index: i64,
}

/// Go `UncloakToolName(name, nil)` @ `82f140b`.
fn uncloak_tool_name(name: &str) -> &str {
    let name = name.strip_prefix("proxy_").unwrap_or(name);
    name.strip_suffix("_ide").unwrap_or(name)
}

/// Go `SanitizeClaudeToolID` @ `82f140b`: ids outside
/// `[a-zA-Z0-9_-]+` become `toolu_<sha256 hex prefix>`.
fn sanitize_claude_tool_id(id: &str) -> String {
    if id.is_empty()
        || id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return id.to_string();
    }
    format!("toolu_{}", &sha256_hex(id.as_bytes())[..24])
}

/// SHA-256 hex digest (FIPS 180-4), hand-rolled: the translator
/// crate stays dependency-light and this is its only hash.
#[allow(
    clippy::many_single_char_names,
    clippy::too_many_lines,
    clippy::chunks_exact_to_as_chunks,
    clippy::format_collect
)] // FIPS 180-4 notation, verbatim
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(v);
        }
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

/// Translates `OpenAI` chat stream chunks into Anthropic SSE events
/// (`message_start`, `content_block_*`, `message_delta`/`stop`).
///
/// Block lifecycle mirrors Go `TranslateOpenAIToClaudeStreamSession`
/// and `EnsureStreamClosed` @ `82f140b` (TR6): tool argument
/// fragments are buffered, never streamed; at `finish` each
/// visible tool emits one sanitized `input_json_delta` then its
/// `content_block_stop`, in first-seen order (Go iterates a map —
/// deterministic order is the recorded improvement). Text is
/// streamed until a DSML open marker, then buffered and flushed
/// cleaned at `finish`; a trailing split-tag probe is held back
/// and emitted as plain text if it never completes. Tool blocks
/// stay open across interleaved text/thinking blocks, which mint
/// fresh indices. Caller-tools bridging (Zen-scoped, no Go
/// counterpart) is preserved: dropped calls flush after the
/// visible tools, args sanitized under the bridged name.
#[allow(clippy::struct_excessive_bools)] // mirrors the Go encoder state
pub struct AnthropicEncoder {
    model: String,
    /// Model was seeded at construction (Go `SeedStreamState`):
    /// state exists before the first chunk, so a zero-choice
    /// sidecar still opens the message. Unseeded, state is
    /// created by the first choice chunk and sidecars are lost.
    seeded: bool,
    saw_choice: bool,
    tools: Option<CallerTools>,
    started: bool,
    finished: bool,
    next_index: i64,
    thinking_started: bool,
    thinking_index: i64,
    text_started: bool,
    text_closed: bool,
    text_index: i64,
    dsml_buffer: String,
    dsml_buffered: bool,
    tool_calls: HashMap<i64, AnthTool>,
    tool_order: Vec<i64>,
    /// Argument fragments per tool index, including fragments that
    /// arrive before the call registers (Go `ToolArgBuffers`).
    arg_buffers: HashMap<i64, String>,
    arg_bytes_total: usize,
    buffer_overflow: Option<&'static str>,
    input_tokens: i64,
    output_tokens: i64,
    cached_tokens: i64,
    cache_creation_tokens: i64,
    reasoning_tokens: i64,
    pricing_seed: PricingSeed,
    prompt_estimate: i64,
    /// A usage object arrived at least once (Go `state.Usage`).
    saw_usage: bool,
    /// Terminal usage frozen: Go emits the terminal at the
    /// finish chunk when usage is known, else at the trailing
    /// usage chunk; later usage never re-opens it.
    usage_frozen: bool,
    stop_reason: String,
    raw_finish: String,
    finish_seen: bool,
    final_stop: String,
}

impl AnthropicEncoder {
    #[must_use]
    pub fn new(model: &str, tools: Option<CallerTools>) -> Self {
        Self {
            seeded: !model.is_empty(),
            saw_choice: false,
            model: model.to_string(),
            tools,
            started: false,
            finished: false,
            next_index: 0,
            thinking_started: false,
            thinking_index: 0,
            text_started: false,
            text_closed: false,
            text_index: 0,
            dsml_buffer: String::new(),
            dsml_buffered: false,
            tool_calls: HashMap::new(),
            tool_order: Vec::new(),
            arg_buffers: HashMap::new(),
            arg_bytes_total: 0,
            buffer_overflow: None,
            input_tokens: 0,
            output_tokens: 0,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
            pricing_seed: PricingSeed::default(),
            prompt_estimate: 0,
            saw_usage: false,
            usage_frozen: false,
            stop_reason: String::new(),
            raw_finish: String::new(),
            finish_seen: false,
            final_stop: String::new(),
        }
    }

    /// Seed the body-size prompt estimate (Go
    /// `SeedStreamPromptEstimate`): stands in for terminal
    /// `input_tokens` when the upstream reports no prompt count.
    /// Non-positive is unknown and ignored.
    pub fn set_prompt_estimate(&mut self, tokens: i64) {
        if tokens > 0 {
            self.prompt_estimate = tokens;
        }
    }

    /// Seed the serving provider/model pricing pair (Go
    /// `SeedStreamPricing`): the terminal usage block stamps
    /// the same cost the activity ledger records.
    pub fn set_pricing_seed(&mut self, seed: PricingSeed) {
        self.pricing_seed = seed;
    }

    /// Emit `message_start`. `push` and `finish` call it implicitly
    /// (using the first chunk's id/model) when it was not called
    /// explicitly. With no construction model it defers to the
    /// first chunk so the chunk's model can echo (Go state created
    /// from the chunk; a seeded model wins, as Go's handler seed).
    pub fn start(&mut self) -> Vec<String> {
        if self.model.is_empty() {
            return Vec::new();
        }
        self.start_with_id(&Value::Undefined)
    }

    fn start_with_id(&mut self, id: &Value) -> Vec<String> {
        if self.started {
            return Vec::new();
        }
        self.started = true;
        // Go: cleanID strips the first `chatcmpl-`; empty or bare
        // `chat` mints `msg_<nanos>`.
        let raw = as_str(id).unwrap_or("");
        let clean = raw.replacen("chatcmpl-", "", 1);
        let id_str = if clean.is_empty() || clean == "chat" {
            format!("msg_{}", now_base36())
        } else {
            clean
        };
        let model = if self.model.is_empty() {
            "claude-3-5-sonnet"
        } else {
            &self.model
        };
        vec![sse_event_frame(
            "message_start",
            &obj(vec![
                mem("type", str_val("message_start")),
                mem(
                    "message",
                    obj(vec![
                        mem("id", str_val(&id_str)),
                        mem("type", str_val("message")),
                        mem("role", str_val("assistant")),
                        mem("model", str_val(model)),
                        mem("content", Value::Array(Vec::new())),
                        mem("stop_reason", Value::Null),
                        mem("stop_sequence", Value::Null),
                        mem(
                            "usage",
                            obj(vec![
                                mem("input_tokens", Value::from(0_i64)),
                                mem("output_tokens", Value::from(0_i64)),
                            ]),
                        ),
                    ]),
                ),
            ]),
        )]
    }

    /// Go usage capture: positive fields overwrite, zeros are
    /// "not reported". Cached is flat `cached_tokens`, else
    /// `prompt_tokens_details.cached_tokens` (`GetCachedTokens`).
    fn capture_usage(&mut self, chunk: &Value) {
        if self.usage_frozen {
            return;
        }
        let usage = get(chunk, "usage");
        // Not `is_obj`: that counts Undefined as an object.
        if !matches!(usage, Value::Object(_)) {
            return;
        }
        self.saw_usage = true;
        if usage_int(&usage, "prompt_tokens") > 0 {
            self.input_tokens = usage_int(&usage, "prompt_tokens");
        }
        if usage_int(&usage, "completion_tokens") > 0 {
            self.output_tokens = usage_int(&usage, "completion_tokens");
        }
        let flat = usage_int(&usage, "cached_tokens");
        let nested = usage_int(&get(&usage, "prompt_tokens_details"), "cached_tokens");
        if flat > 0 {
            self.cached_tokens = flat;
        } else if nested > 0 {
            self.cached_tokens = nested;
        }
        if usage_int(&usage, "cache_creation_input_tokens") > 0 {
            self.cache_creation_tokens = usage_int(&usage, "cache_creation_input_tokens");
        }
        // Go replaces completion-token details when present, so
        // reasoning is captured; the flat 1-hour cache-creation
        // field is not captured in Go stream state, so stream
        // pricing misses the 1-hour split (parity, ledgered).
        let details = get(&usage, "completion_tokens_details");
        if matches!(details, Value::Object(_)) {
            self.reasoning_tokens = usage_int(&details, "reasoning_tokens");
        }
    }

    fn stop_thinking(&mut self, out: &mut Vec<String>) {
        if !self.thinking_started {
            return;
        }
        self.thinking_started = false;
        out.push(block_stop_frame(self.thinking_index));
    }

    fn stop_text(&mut self, out: &mut Vec<String>) {
        if !self.text_started || self.text_closed {
            return;
        }
        self.text_closed = true;
        self.text_started = false;
        out.push(block_stop_frame(self.text_index));
    }

    /// Go `streamText`: stop thinking, open a text block if none
    /// is open (a stopped block mints a fresh index), delta.
    fn stream_text(&mut self, out: &mut Vec<String>, text: &str) {
        if text.is_empty() {
            return;
        }
        self.stop_thinking(out);
        if !self.text_started {
            self.text_index = self.next_index;
            self.next_index += 1;
            self.text_started = true;
            self.text_closed = false;
            out.push(block_start_frame(
                self.text_index,
                obj(vec![mem("type", str_val("text")), mem("text", str_val(""))]),
            ));
        }
        out.push(delta_frame(
            self.text_index,
            obj(vec![
                mem("type", str_val("text_delta")),
                mem("text", str_val(text)),
            ]),
        ));
    }

    /// Go `flushDSML`: held split-tag probe goes out as plain
    /// text; buffered DSML flushes cleaned prose (into the open
    /// text block, or a fresh one when finish already stopped it)
    /// plus `tool_use` blocks with `dsml-<index>` ids. DSML args
    /// are emitted as extracted, unsanitized, delta only when
    /// non-empty — exactly Go.
    fn flush_dsml(&mut self, out: &mut Vec<String>) {
        if !self.dsml_buffered {
            if !self.dsml_buffer.is_empty() {
                let held = std::mem::take(&mut self.dsml_buffer);
                self.stream_text(out, &held);
            }
            return;
        }
        self.dsml_buffered = false;
        let buffered = std::mem::take(&mut self.dsml_buffer);
        let (cleaned, calls) = crate::dsml::extract_dsml_tool_calls(&buffered);
        if !cleaned.is_empty() {
            if !self.text_started {
                self.text_index = self.next_index;
                self.next_index += 1;
                self.text_started = true;
                self.text_closed = false;
                out.push(block_start_frame(
                    self.text_index,
                    obj(vec![mem("type", str_val("text")), mem("text", str_val(""))]),
                ));
            }
            out.push(delta_frame(
                self.text_index,
                obj(vec![
                    mem("type", str_val("text_delta")),
                    mem("text", str_val(&cleaned)),
                ]),
            ));
            self.text_closed = true;
            self.text_started = false;
            out.push(block_stop_frame(self.text_index));
        }
        for call in calls {
            let index = self.next_index;
            self.next_index += 1;
            self.stop_thinking(out);
            self.stop_text(out);
            out.push(block_start_frame(
                index,
                obj(vec![
                    mem("type", str_val("tool_use")),
                    mem("id", str_val(&format!("dsml-{index}"))),
                    mem("name", str_val(&call.name)),
                    mem("input", obj(Vec::new())),
                ]),
            ));
            if !call.arguments.is_empty() {
                out.push(delta_frame(
                    index,
                    obj(vec![
                        mem("type", str_val("input_json_delta")),
                        mem("partial_json", str_val(&call.arguments)),
                    ]),
                ));
            }
            out.push(block_stop_frame(index));
        }
    }

    /// Translate one `chat.completion.chunk` into Anthropic SSE
    /// frames.
    #[allow(clippy::too_many_lines)] // one recorded stream pass
    pub fn push(&mut self, chunk: &Value) -> Vec<String> {
        if self.finished {
            return Vec::new();
        }
        if !self.started && !self.seeded && first_choice(chunk).is_none() {
            // Unseeded zero-choice sidecar: Go creates no state
            // and drops the chunk (usage included).
            return Vec::new();
        }
        if self.model.is_empty()
            && let Some(model) = as_str(&get(chunk, "model"))
            && !model.is_empty()
        {
            self.model = model.to_string();
        }
        let mut out = self.start_with_id(&get(chunk, "id"));
        self.capture_usage(chunk);
        if self.finish_seen && self.saw_usage {
            self.usage_frozen = true;
        }
        let Some(choice) = first_choice(chunk) else {
            return out;
        };
        self.saw_choice = true;
        let delta = choice_delta(&choice);

        let reasoning_text = extract_reasoning_text(&delta);
        if !reasoning_text.is_empty() {
            self.stop_text(&mut out);
            if !self.thinking_started {
                self.thinking_index = self.next_index;
                self.next_index += 1;
                self.thinking_started = true;
                out.push(block_start_frame(
                    self.thinking_index,
                    obj(vec![
                        mem("type", str_val("thinking")),
                        mem("thinking", str_val("")),
                    ]),
                ));
            }
            out.push(delta_frame(
                self.thinking_index,
                obj(vec![
                    mem("type", str_val("thinking_delta")),
                    mem("thinking", str_val(&reasoning_text)),
                ]),
            ));
        }

        // Content: stream prose, buffer from the first DSML open
        // marker, hold back a trailing split-tag probe (Go §3).
        let content_text = content_parts(&get(&delta, "content")).0;
        if !content_text.is_empty() {
            if self.dsml_buffered {
                if self.dsml_buffer.len() + content_text.len() > MAX_DSML_BUFFER_BYTES {
                    self.buffer_overflow
                        .get_or_insert("DSML buffer exceeded `1 MiB` cap");
                } else {
                    self.dsml_buffer.push_str(&content_text);
                }
            } else {
                let combined = format!("{}{content_text}", self.dsml_buffer);
                if let Some(at) = crate::dsml::any_open_index(&combined) {
                    if at > 0 {
                        self.stream_text(&mut out, &combined[..at]);
                    }
                    self.dsml_buffer = combined[at..].to_string();
                    self.dsml_buffered = true;
                } else {
                    let (stream, hold) = crate::dsml::stream_split(&combined);
                    let (stream, hold) = (stream.to_string(), hold.to_string());
                    if !stream.is_empty() {
                        self.stream_text(&mut out, &stream);
                    }
                    self.dsml_buffer = hold;
                }
            }
        }

        let tcs = get(&delta, "tool_calls");
        if is_arr(&tcs) {
            for tc in items(&tcs) {
                let ti = if is_num(&get(&tc, "index")) {
                    int_num(&get(&tc, "index"))
                } else {
                    0
                };
                let raw_name = as_str(&get(&get(&tc, "function"), "name"))
                    .unwrap_or("")
                    .to_string();
                let mut id = get(&tc, "id");
                if !truthy(&id)
                    && !self.tool_calls.contains_key(&ti)
                    && !uncloak_tool_name(&raw_name).is_empty()
                {
                    // Id-less upstreams: mint on the first named
                    // delta or the buffered args drop at finish.
                    id = str_val(&format!(
                        "call_{}_{}_{ti}",
                        uncloak_tool_name(&raw_name),
                        now_base36()
                    ));
                }
                if truthy(&id) && !self.tool_calls.contains_key(&ti) {
                    // New tool: a nameless (or cloak-only) first
                    // delta registers nothing and buffers nothing.
                    let name = uncloak_tool_name(&raw_name);
                    if name.is_empty() {
                        continue;
                    }
                    let dropped = self
                        .tools
                        .as_ref()
                        .is_some_and(|t| !t.has(&raw_name) && !t.has(name));
                    let has_translate =
                        dropped && self.tools.as_ref().is_some_and(|t| t.has_bridge(&raw_name));
                    let block_index = if dropped {
                        -1
                    } else {
                        self.stop_thinking(&mut out);
                        self.stop_text(&mut out);
                        let index = self.next_index;
                        self.next_index += 1;
                        out.push(block_start_frame(
                            index,
                            obj(vec![
                                mem("type", str_val("tool_use")),
                                mem("id", str_val(&sanitize_claude_tool_id(str_or(&id, "")))),
                                mem("name", str_val(name)),
                                mem("input", obj(Vec::new())),
                            ]),
                        ));
                        index
                    };
                    self.tool_calls.insert(
                        ti,
                        AnthTool {
                            dropped,
                            id,
                            name: name.to_string(),
                            raw_name,
                            has_translate,
                            block_index,
                        },
                    );
                    self.tool_order.push(ti);
                }
                if let Some(args) = as_str(&get(&get(&tc, "function"), "arguments"))
                    && !args.is_empty()
                {
                    let buf = self.arg_buffers.entry(ti).or_default();
                    if buf.len() + args.len() > MAX_TOOL_ARG_BYTES
                        || self.arg_bytes_total + args.len() > MAX_TOTAL_ARG_BYTES
                    {
                        // Abort mid-tool: drop further fragments,
                        // finish() fails named instead of emitting
                        // truncated args.
                        self.buffer_overflow.get_or_insert(
                            "tool argument buffer exceeded cap (1 MiB/tool, 4 MiB total)",
                        );
                    } else {
                        buf.push_str(args);
                        self.arg_bytes_total += args.len();
                    }
                }
            }
        }

        if let Some(finish) = as_str(&get(&choice, "finish_reason")) {
            self.finish_seen = true;
            self.raw_finish = finish.to_string();
            self.stop_reason = map_stop(finish).to_string();
        }
        if self.finish_seen && self.saw_usage {
            self.usage_frozen = true;
        }
        out
    }

    /// Flush buffered tool calls (one sanitized delta + stop
    /// each), DSML, bridged caller-tools calls, then emit
    /// `message_delta` + `message_stop`. Idempotent; later calls
    /// return nothing. Ordering mirrors Go: a seen `finish_reason`
    /// closes thinking, then text, then flushes DSML; without one
    /// (`EnsureStreamClosed`) DSML flushes before the text stop.
    #[allow(clippy::too_many_lines)] // one recorded stream pass
    pub fn finish(&mut self) -> Vec<String> {
        if self.finished {
            return Vec::new();
        }
        if let Some(reason) = self.buffer_overflow {
            return self.fail(reason);
        }
        self.finished = true;
        if !self.started && !self.seeded && !self.saw_choice {
            // No state was ever created: Go `EnsureStreamClosed`
            // emits nothing for an unknown session.
            return Vec::new();
        }
        let mut out = self.start_with_id(&Value::Undefined);
        if self.finish_seen {
            self.stop_thinking(&mut out);
            self.stop_text(&mut out);
            self.flush_dsml(&mut out);
        } else {
            self.stop_thinking(&mut out);
            self.flush_dsml(&mut out);
            self.stop_text(&mut out);
        }
        // Visible tools: one sanitized delta + stop each, in
        // first-seen order (Go map order is nondeterministic).
        for ti in self.tool_order.clone() {
            let Some(tool) = self.tool_calls.get(&ti) else {
                continue;
            };
            if tool.dropped {
                continue;
            }
            let buffered = self.arg_buffers.get(&ti).cloned().unwrap_or_default();
            let sanitized = crate::sanitize::sanitize_tool_args(&tool.name, &buffered);
            out.push(delta_frame(
                tool.block_index,
                obj(vec![
                    mem("type", str_val("input_json_delta")),
                    mem("partial_json", str_val(&sanitized)),
                ]),
            ));
            out.push(block_stop_frame(tool.block_index));
        }
        // Bridged dropped calls (caller-tools, Zen-scoped): start
        // + sanitized delta + stop, after the visible tools.
        let mut bridged = false;
        for ti in self.tool_order.clone() {
            let Some(tool) = self.tool_calls.get(&ti) else {
                continue;
            };
            if !tool.dropped {
                continue;
            }
            let id = tool_id_or(&tool.id, ti);
            let buffered = self.arg_buffers.get(&ti).cloned().unwrap_or_default();
            let mut call: Option<TranslatedCall> = None;
            if tool.has_translate
                && let Some(tools) = &self.tools
            {
                call = tools.bridge(&tool.raw_name, &buffered, str_or(&id, ""));
            }
            if call.is_none() && self.tools.as_ref().is_some_and(CallerTools::any) {
                // Untranslatable dropped call falls back to `{}`.
                call = Some(TranslatedCall {
                    name: tool.name.clone(),
                    arguments: "{}".to_string(),
                });
            }
            let Some(call) = call else { continue };
            if let Some(tool) = self.tool_calls.get_mut(&ti) {
                tool.dropped = false;
            }
            bridged = true;
            let index = self.next_index;
            self.next_index += 1;
            out.push(block_start_frame(
                index,
                obj(vec![
                    mem("type", str_val("tool_use")),
                    mem("id", id),
                    mem("name", str_val(&call.name)),
                    mem("input", obj(Vec::new())),
                ]),
            ));
            out.push(delta_frame(
                index,
                obj(vec![
                    mem("type", str_val("input_json_delta")),
                    mem(
                        "partial_json",
                        str_val(&crate::sanitize::sanitize_tool_args(
                            &call.name,
                            &call.arguments,
                        )),
                    ),
                ]),
            ));
            out.push(block_stop_frame(index));
        }
        if bridged {
            self.stop_reason = "tool_use".to_string();
        }
        let visible_tools = self.tool_calls.values().any(|t| !t.dropped);
        let mut stop_reason = if self.stop_reason.is_empty() {
            "end_turn".to_string()
        } else {
            self.stop_reason.clone()
        };
        // Dropped-only tools never reached the client: not a
        // tool_use turn. A bare finish_reason=tool_calls with no
        // calls at all keeps Go's tool_use.
        if stop_reason == "tool_use" && !visible_tools && !self.tool_calls.is_empty() {
            stop_reason = "end_turn".to_string();
        }
        self.final_stop.clone_from(&stop_reason);
        // Go `claudeFinalUsage`: input is prompt minus cached
        // (clamped), cache split members only when positive, the
        // seeded estimate stands in for a zero input. The cost
        // stamp prices the reported usage before the estimate
        // fallback; no usage object, no stamp.
        let mut input = (self.input_tokens - self.cached_tokens).max(0);
        if input == 0 && self.prompt_estimate > 0 {
            input = self.prompt_estimate;
        }
        let mut usage = vec![
            mem("input_tokens", Value::from(input)),
            mem("output_tokens", Value::from(self.output_tokens)),
        ];
        if self.cached_tokens > 0 {
            usage.push(mem(
                "cache_read_input_tokens",
                Value::from(self.cached_tokens),
            ));
        }
        if self.cache_creation_tokens > 0 {
            usage.push(mem(
                "cache_creation_input_tokens",
                Value::from(self.cache_creation_tokens),
            ));
        }
        if self.saw_usage {
            usage.extend(cost_members(
                &self.pricing_seed,
                TokenCounts {
                    prompt_tokens: self.input_tokens,
                    completion_tokens: self.output_tokens,
                    cached_tokens: self.cached_tokens,
                    cache_creation_tokens: self.cache_creation_tokens,
                    cache_creation_1h_tokens: 0,
                    reasoning_tokens: self.reasoning_tokens,
                },
            ));
        }
        out.push(sse_event_frame(
            "message_delta",
            &obj(vec![
                mem("type", str_val("message_delta")),
                mem(
                    "delta",
                    obj(vec![
                        mem("stop_reason", str_val(&stop_reason)),
                        mem("stop_sequence", Value::Null),
                    ]),
                ),
                mem("usage", obj(usage)),
            ]),
        ));
        out.push(sse_event_frame(
            "message_stop",
            &obj(vec![mem("type", str_val("message_stop"))]),
        ));
        out
    }

    /// Emit an Anthropic error event.
    pub fn fail(&mut self, message: &str) -> Vec<String> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let lower = message.to_lowercase().replace('\u{17f}', "s");
        let err_type =
            if lower.contains("overload") || lower.contains("busy") || lower.contains("capacity") {
                "overloaded_error"
            } else {
                "api_error"
            };
        let mut out = self.start_with_id(&Value::Undefined);
        out.push(sse_event_frame(
            "error",
            &obj(vec![
                mem("type", str_val("error")),
                mem(
                    "error",
                    obj(vec![
                        mem("type", str_val(err_type)),
                        mem("message", str_val(message)),
                    ]),
                ),
            ]),
        ));
        out
    }
}

fn block_start_frame(index: i64, block: Value) -> String {
    sse_event_frame(
        "content_block_start",
        &obj(vec![
            mem("type", str_val("content_block_start")),
            mem("index", Value::from(index)),
            mem("content_block", block),
        ]),
    )
}

fn block_stop_frame(index: i64) -> String {
    sse_event_frame(
        "content_block_stop",
        &obj(vec![
            mem("type", str_val("content_block_stop")),
            mem("index", Value::from(index)),
        ]),
    )
}

fn delta_frame(index: i64, delta: Value) -> String {
    sse_event_frame(
        "content_block_delta",
        &obj(vec![
            mem("type", str_val("content_block_delta")),
            mem("index", Value::from(index)),
            mem("delta", delta),
        ]),
    )
}

fn tool_id_or(id: &Value, tool_index: i64) -> Value {
    if truthy(id) {
        id.clone()
    } else {
        str_val(&format!("toolu_{tool_index}_{}", now_base36()))
    }
}

// ---------- Responses stream encoder ----------

/// Go `extractCustomToolInput` @`82f140b`: unwrap the
/// `{"input":"..."}` chat envelope a custom tool's freeform
/// argument rides in; anything else (unparseable, non-object, or
/// a non-string `input`) passes through verbatim. Duplicate keys
/// are last-wins, as in Go's decoded maps.
fn extract_custom_tool_input(arguments: &str) -> String {
    if let Some(parsed @ Value::Object(_)) = parse_json(arguments)
        && let Some(input) = members(&parsed)
            .into_iter()
            .rev()
            .find(|(key, _)| key == "input")
            .and_then(|(_, value)| as_str(&value).map(str::to_string))
    {
        return input;
    }
    arguments.to_string()
}

#[derive(Clone)]
#[allow(clippy::struct_excessive_bools)] // mirrors the Go encoder state
struct RespStreamCall {
    item_id: String,
    call_id: String,
    name: String,
    args: String,
    output_index: i64,
    dropped: bool,
    has_translate: bool,
    bridged: bool,
    /// Go `FuncItemAdded`: the output item is announced only
    /// once both the call id and the function name are known
    /// (providers split them across chunks).
    announced: bool,
}

/// Go `holdMarkdownBoundary` (`responses_markdown.go`) @`82f140b`:
/// split text into an immediately-emittable prefix and a held
/// trailing incomplete Markdown opener (fence info run capped at
/// 32 bytes, 1–2 trailing backticks, 1–3 trailing asterisks, each
/// in opener context — a preceding `[A-Za-z0-9_]` means closer).
/// A plain closing fence is emitted, never held.
fn hold_markdown_boundary(text: &str) -> (&str, &str) {
    const MAX_MARKDOWN_HOLD: usize = 32;
    if text.is_empty() {
        return ("", "");
    }
    // Only the final line can end mid-opener: ```<info> with no
    // backtick/CR/LF in the info run.
    let line_start = text.rfind('\n').map_or(0, |i| i + 1);
    let final_line = &text[line_start..];
    if let Some(info) = final_line.strip_prefix("```")
        && !info.is_empty()
        && !info.contains(['`', '\r', '\n'])
    {
        if text.len() - line_start <= MAX_MARKDOWN_HOLD {
            return (&text[..line_start], final_line);
        }
        return (text, "");
    }
    let opener_context = |start: usize| {
        start == 0
            || !text[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    for (marker, max_run) in [('`', 2), ('*', 3)] {
        let run = text.chars().rev().take_while(|c| *c == marker).count();
        if (1..=max_run).contains(&run) {
            let start = text.len() - run;
            if opener_context(start) {
                return (&text[..start], &text[start..]);
            }
        }
    }
    (text, "")
}

struct RespStreamItem {
    output_index: i64,
    item: Value,
}

struct RespTextItem {
    id: String,
    output_index: i64,
    text: String,
    closed: bool,
}

/// Go `extractThinkingText` (`response_content.go`) @`82f140b`: a
/// string `thinking` wins verbatim (even empty), an array joins its
/// string / `{text}` entries, anything else falls back to `text`.
fn extract_thinking_text(part: &Value) -> String {
    let thinking = get(part, "thinking");
    if let Some(s) = as_str(&thinking) {
        return s.to_string();
    }
    if is_arr(&thinking) {
        let mut out = String::new();
        for entry in items(&thinking) {
            if let Some(s) = as_str(&entry) {
                out.push_str(s);
            } else if let Some(s) = as_str(&get(&entry, "text")) {
                out.push_str(s);
            }
        }
        return out;
    }
    str_or(&get(part, "text"), "").to_string()
}

/// Go `extractContentParts` @`82f140b`: split a delta `content`
/// value into (visible text, thinking text). A string is all
/// visible; an array contributes its `text` parts to the visible
/// side and its `thinking` parts to the thinking side, in order;
/// every other shape contributes nothing.
fn content_parts(content: &Value) -> (String, String) {
    if let Some(s) = as_str(content) {
        return (s.to_string(), String::new());
    }
    let (mut text, mut think) = (String::new(), String::new());
    if is_arr(content) {
        for part in items(content) {
            match str_or(&get(&part, "type"), "") {
                "thinking" => think.push_str(&extract_thinking_text(&part)),
                "text" => text.push_str(str_or(&get(&part, "text"), "")),
                _ => {}
            }
        }
    }
    (text, think)
}

/// Go `extractReasoningText` (`response_usage.go`) @`82f140b`:
/// first non-empty of `reasoning_content`, `reason_result`,
/// `reasoning`, `reasoning_details` (per entry `text` else
/// `content`; a bare string entry is its text), then thinking
/// parts inside an array `content`. Exactly one source wins;
/// sources never concatenate.
fn extract_reasoning_text(delta: &Value) -> String {
    for key in ["reasoning_content", "reason_result", "reasoning"] {
        if let Some(value) = as_str(&get(delta, key))
            && !value.is_empty()
        {
            return value.to_string();
        }
    }
    let details = get(delta, "reasoning_details");
    if is_arr(&details) {
        let mut out = String::new();
        for detail in items(&details) {
            if let Some(s) = as_str(&detail) {
                out.push_str(s);
            } else if let Some(text) = as_str(&get(&detail, "text"))
                && !text.is_empty()
            {
                out.push_str(text);
            } else if let Some(content) = as_str(&get(&detail, "content")) {
                out.push_str(content);
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    content_parts(&get(delta, "content")).1
}

/// Translates `OpenAI` chat stream chunks into Responses SSE events
/// (`response.created`/`in_progress`, output-item/content-part
/// lifecycle, reasoning summary, function-call arguments,
/// `response.completed`).
#[allow(clippy::struct_excessive_bools)] // mirrors the Go encoder state
pub struct ResponsesEncoder {
    model: String,
    tools: Option<CallerTools>,
    custom_tool_names: HashSet<String>,
    started: bool,
    finished: bool,
    response_id: String,
    created_at: i64,
    /// Go/JS index reuse: message and reasoning items carry
    /// the choice index, tool items the tool-call index —
    /// both are commonly 0 (Jayden parity decision
    /// 2026-12-23, decolua openai-responses.js idx/tcIdx).
    /// Terminal `response.output` still keeps every item in
    /// emission order (Pax acceptance: no index-keyed
    /// overwrite dropping the message).
    choice_index: i64,
    message: Option<RespTextItem>,
    reasoning: Option<RespTextItem>,
    /// Go `ReasoningBuf`: every reasoning delta ever emitted,
    /// including orphan `</think>` text before the item opens and
    /// deltas after it closes; the done frames carry the buffer
    /// as of close.
    reasoning_buf: String,
    /// Go `InThinking`: inside an inline `<think>` block split
    /// out of delta content, across chunk boundaries.
    in_thinking: bool,
    /// Go `MsgHoldBuf`: trailing incomplete Markdown opener
    /// deferred to the next text chunk (flushed on close).
    msg_hold: String,
    calls: HashMap<i64, RespStreamCall>,
    call_order: Vec<i64>,
    items: Vec<RespStreamItem>,
    input_tokens: i64,
    output_tokens: i64,
    saw_usage: bool,
    usage_source: Value,
    raw_finish: String,
    seq: i64,
}

impl ResponsesEncoder {
    #[must_use]
    pub fn new(model: &str, tools: Option<CallerTools>) -> Self {
        let seq = next_resp_seq();
        Self {
            model: model.to_string(),
            tools,
            custom_tool_names: HashSet::new(),
            started: false,
            finished: false,
            response_id: format!("resp_{}{}", now_base36(), base36_of(seq)),
            created_at: now_milli() / 1000,
            choice_index: 0,
            message: None,
            reasoning: None,
            reasoning_buf: String::new(),
            in_thinking: false,
            msg_hold: String::new(),
            calls: HashMap::new(),
            call_order: Vec::new(),
            items: Vec::new(),
            input_tokens: 0,
            output_tokens: 0,
            saw_usage: false,
            usage_source: obj(Vec::new()),
            raw_finish: String::new(),
            seq: 0,
        }
    }

    /// Go `ResponsesState.SetCustomToolNames` @`82f140b`: mark
    /// which function names are freeform custom tools, so their
    /// calls replay as `custom_tool_call` items with
    /// `custom_tool_call_input` events instead of JSON arguments.
    /// Replaces any previous set; each name is stored bare and
    /// `functions.`-stripped.
    pub fn set_custom_tool_names(&mut self, names: &[String]) {
        self.custom_tool_names = names
            .iter()
            .flat_map(|name| {
                [
                    name.clone(),
                    name.strip_prefix("functions.").unwrap_or(name).to_string(),
                ]
            })
            .collect();
    }

    /// Go `isCustomTool`: bare or `functions.`-prefixed spelling.
    fn is_custom_tool(&self, name: &str) -> bool {
        !name.is_empty()
            && (self.custom_tool_names.contains(name)
                || self
                    .custom_tool_names
                    .contains(name.strip_prefix("functions.").unwrap_or(name)))
    }

    /// One tool-call output item: `custom_tool_call` carrying
    /// freeform `input`, or `function_call` carrying JSON
    /// `arguments` (Go `emitToolCall`/`closeToolCall` item shape;
    /// `status` is this encoder's existing lifecycle field).
    fn tool_item(&self, call: &RespStreamCall, status: &str, payload: &str) -> Value {
        let custom = self.is_custom_tool(&call.name);
        obj(vec![
            mem("id", str_val(&call.item_id)),
            mem(
                "type",
                str_val(if custom {
                    "custom_tool_call"
                } else {
                    "function_call"
                }),
            ),
            mem("status", str_val(status)),
            mem("call_id", str_val(&call.call_id)),
            mem("name", str_val(&call.name)),
            mem(if custom { "input" } else { "arguments" }, str_val(payload)),
        ])
    }

    /// Go stamps every event with `sequence_number` from 1.
    fn frame(&mut self, type_: &str, data: &Value) -> String {
        self.seq += 1;
        let data = data.with("sequence_number", Value::from(self.seq));
        responses_event_frame(type_, &data)
    }

    /// Go lazy start: `response.created`/`in_progress` wait for
    /// the first chunk carrying a choice; usage-only and empty
    /// chunks emit nothing. Explicit start is therefore a no-op.
    pub fn start(&mut self) -> Vec<String> {
        Vec::new()
    }

    fn open(&mut self) -> Vec<String> {
        if self.started {
            return Vec::new();
        }
        self.started = true;
        // Go responses_stream.go @82f140b exact shapes: created
        // carries background/error/output, in_progress is minimal,
        // neither carries model/usage.
        let created = obj(vec![mem(
            "response",
            obj(vec![
                mem("id", str_val(&self.response_id)),
                mem("object", str_val("response")),
                mem("created_at", Value::from(self.created_at)),
                mem("status", str_val("in_progress")),
                mem("background", Value::Bool(false)),
                mem("error", Value::Null),
                mem("output", Value::Array(Vec::new())),
            ]),
        )]);
        let in_progress = obj(vec![mem(
            "response",
            obj(vec![
                mem("id", str_val(&self.response_id)),
                mem("object", str_val("response")),
                mem("created_at", Value::from(self.created_at)),
                mem("status", str_val("in_progress")),
            ]),
        )]);
        vec![
            self.frame("response.created", &created),
            self.frame("response.in_progress", &in_progress),
        ]
    }

    /// Translate one `chat.completion.chunk` into Responses SSE
    /// frames.
    #[allow(clippy::too_many_lines)] // one recorded stream pass
    pub fn push(&mut self, chunk: &Value) -> Vec<String> {
        if self.finished {
            return Vec::new();
        }
        if truthy(&get(chunk, "usage")) {
            self.usage_source = get(chunk, "usage");
        }
        apply_usage(
            chunk,
            &mut self.input_tokens,
            &mut self.output_tokens,
            &mut self.saw_usage,
        );
        let Some(choice) = first_choice(chunk) else {
            return Vec::new();
        };
        if !self.started
            && let Some(id) = as_str(&get(chunk, "id"))
            && !id.is_empty()
        {
            self.response_id = format!("resp_{id}");
        }
        if is_num(&get(&choice, "index")) {
            self.choice_index = int_num(&get(&choice, "index"));
        }
        let mut out = self.open();
        let delta = choice_delta(&choice);
        if let Some(s) = as_str(&get(&choice, "finish_reason"))
            && !s.is_empty()
        {
            self.raw_finish = s.to_string();
        }

        // Go TranslateOpenAIToResponses @82f140b: the winning
        // reasoning source first, then the content with any
        // inline <think> block split out as reasoning.
        let reasoning_text = extract_reasoning_text(&delta);
        if !reasoning_text.is_empty() {
            out.extend(self.start_reasoning());
            out.extend(self.emit_reasoning_delta(&reasoning_text));
        }
        out.extend(self.translate_content(&delta));

        let tcs = get(&delta, "tool_calls");
        if is_arr(&tcs) && !items(&tcs).is_empty() {
            // Go TranslateOpenAIToResponses: tool calls close the
            // answer first, even an id/name fragment chunk.
            out.extend(self.close_reasoning());
            out.extend(self.close_message());
            for tc in items(&tcs) {
                let index = if is_num(&get(&tc, "index")) {
                    int_num(&get(&tc, "index"))
                } else {
                    0
                };
                if let std::collections::hash_map::Entry::Vacant(slot) = self.calls.entry(index) {
                    slot.insert(RespStreamCall {
                        item_id: String::new(),
                        call_id: String::new(),
                        name: String::new(),
                        args: String::new(),
                        output_index: -1,
                        dropped: false,
                        has_translate: false,
                        bridged: false,
                        announced: false,
                    });
                    self.call_order.push(index);
                }
                // Go emitToolCall: id and name buffer per index
                // (later non-empty fragments win until announced);
                // the item is announced only once both halves are
                // known, so a split custom call is never announced
                // as a plain function call.
                if let Some(name) = as_str(&get(&get(&tc, "function"), "name"))
                    && !name.is_empty()
                {
                    let name = name.to_string();
                    let dropped = self.tools.as_ref().is_some_and(|t| !t.has(&name));
                    let has_translate =
                        dropped && self.tools.as_ref().is_some_and(|t| t.has_bridge(&name));
                    if let Some(call) = self.calls.get_mut(&index)
                        && !call.announced
                    {
                        call.name = name;
                        call.dropped = dropped;
                        call.has_translate = has_translate;
                    }
                }
                if let Some(id) = as_str(&get(&tc, "id"))
                    && !id.is_empty()
                    && let Some(call) = self.calls.get_mut(&index)
                    && !call.announced
                {
                    call.call_id = id.to_string();
                }
                let announce = self.calls.get(&index).is_some_and(|call| {
                    !call.announced
                        && !call.dropped
                        && !call.name.is_empty()
                        && !call.call_id.is_empty()
                });
                if announce {
                    let output_index = index;
                    let custom = self
                        .calls
                        .get(&index)
                        .is_some_and(|call| self.is_custom_tool(&call.name));
                    if let Some(call) = self.calls.get_mut(&index) {
                        call.output_index = output_index;
                        call.item_id = if custom {
                            format!("ctc_{}", call.call_id)
                        } else {
                            format!("fc_{}", base36_rand(10))
                        };
                        call.announced = true;
                    }
                    if let Some(call) = self.calls.get(&index).cloned() {
                        let item = self.tool_item(&call, "in_progress", "");
                        out.push(self.frame(
                            "response.output_item.added",
                            &obj(vec![
                                mem("output_index", Value::from(call.output_index)),
                                mem("item", item),
                            ]),
                        ));
                    }
                }
                if let Some(arg_delta) = as_str(&get(&get(&tc, "function"), "arguments"))
                    && !arg_delta.is_empty()
                {
                    let arg_delta = arg_delta.to_string();
                    let mut frame = None;
                    // Go emitToolCall: fragments buffer from the
                    // first chunk, but argument deltas emit only
                    // after announcement (pre-announcement bytes
                    // ride the done item, never a delta); custom
                    // input emits once at close, after the
                    // {"input":...} wrapper can be unwrapped.
                    let custom = self
                        .calls
                        .get(&index)
                        .is_some_and(|call| self.is_custom_tool(&call.name));
                    let call_snapshot = if let Some(call) = self.calls.get_mut(&index) {
                        call.args.push_str(&arg_delta);
                        (call.announced && !custom).then(|| call.clone())
                    } else {
                        None
                    };
                    if let Some(call) = call_snapshot {
                        frame = Some(self.frame(
                            "response.function_call_arguments.delta",
                            &obj(vec![
                                mem("item_id", str_val(&call.item_id)),
                                mem("output_index", Value::from(call.output_index)),
                                mem("delta", str_val(&arg_delta)),
                            ]),
                        ));
                    }
                    if let Some(frame) = frame {
                        out.push(frame);
                    }
                }
            }
        }
        out
    }

    /// Bridge held-back calls, close open items and emit
    /// `response.completed`. Idempotent.
    #[allow(clippy::too_many_lines)] // one recorded stream pass
    pub fn finish(&mut self) -> Vec<String> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut out = Vec::new();
        for index in self.call_order.clone() {
            let Some(call) = self.calls.get(&index) else {
                continue;
            };
            if !call.dropped {
                continue;
            }
            let mut translated: Option<TranslatedCall> = None;
            if call.has_translate
                && let Some(tools) = &self.tools
            {
                translated = tools.bridge(&call.name, &call.args, &call.call_id);
            }
            if translated.is_none() && self.tools.as_ref().is_some_and(CallerTools::any) {
                let args = if call.args.is_empty() {
                    "{}".to_string()
                } else {
                    call.args.clone()
                };
                translated = Some(TranslatedCall {
                    name: call.name.clone(),
                    arguments: args,
                });
            }
            let Some(translated) = translated else {
                continue;
            };
            if let Some(call) = self.calls.get_mut(&index) {
                call.name = translated.name;
                call.args = translated.arguments;
                call.dropped = false;
                call.bridged = true;
                // Bridged caller-tools calls are this encoder's
                // own surface: mint the id the provider never
                // sent so the bridged item is still well-formed.
                if call.call_id.is_empty() {
                    call.call_id = format!("call_{}", base36_rand(10));
                }
                if call.item_id.is_empty() {
                    call.item_id = format!("fc_{}", base36_rand(10));
                }
            }
        }
        // Go closeToolCall: a call whose id never arrived closes
        // nothing; a nameless call is dropped here instead of
        // Go's done-without-added `name:""` item (documented
        // divergence — a Responses item requires a name).
        let visible: Vec<i64> = self
            .call_order
            .iter()
            .copied()
            .filter(|i| {
                self.calls
                    .get(i)
                    .is_some_and(|c| !c.dropped && (c.announced || c.bridged))
            })
            .collect();
        if self.message.is_none() && visible.is_empty() && self.msg_hold.is_empty() {
            // Reasoning-only reply folds into a message. With
            // neither reasoning nor a visible call (empty stream,
            // dropped/unannounced calls) Go emits no message
            // item at all.
            let fold = if self.calls.is_empty() {
                self.reasoning
                    .as_ref()
                    .map_or_else(String::new, |r| r.text.clone())
            } else {
                String::new()
            };
            out.extend(self.close_reasoning());
            if !fold.is_empty() {
                out.extend(self.append_text(&fold));
            }
        }
        out.extend(self.close_reasoning());
        out.extend(self.close_message());
        for index in &visible {
            let Some(call) = self.calls.get(index) else {
                continue;
            };
            if !call.bridged {
                continue;
            }
            let output_index = *index;
            let custom = self
                .calls
                .get(index)
                .is_some_and(|call| self.is_custom_tool(&call.name));
            if let Some(call) = self.calls.get_mut(index) {
                call.output_index = output_index;
                // The bridged name decides the item kind, so the
                // id prefix follows it (ctc_ for a custom target).
                if custom {
                    call.item_id = format!("ctc_{}", call.call_id);
                } else if call.item_id.starts_with("ctc_") {
                    call.item_id = format!("fc_{}", base36_rand(10));
                }
            }
            let Some(call) = self.calls.get(index).cloned() else {
                continue;
            };
            let item = self.tool_item(&call, "in_progress", "");
            out.push(self.frame(
                "response.output_item.added",
                &obj(vec![
                    mem("output_index", Value::from(call.output_index)),
                    mem("item", item),
                ]),
            ));
            if !self.is_custom_tool(&call.name) {
                out.push(self.frame(
                    "response.function_call_arguments.delta",
                    &obj(vec![
                        mem("item_id", str_val(&call.item_id)),
                        mem("output_index", Value::from(call.output_index)),
                        mem("delta", str_val(&call.args)),
                    ]),
                ));
            }
        }
        for index in &visible {
            let Some(call) = self.calls.get(index).cloned() else {
                continue;
            };
            let args = if call.args.is_empty() {
                "{}".to_string()
            } else {
                call.args.clone()
            };
            // Go closeToolCall: a custom call closes with one
            // input delta + done carrying the unwrapped freeform
            // input, never function_call_arguments events.
            let (payload, close_frames) = if self.is_custom_tool(&call.name) {
                let input = extract_custom_tool_input(&args);
                let frames = vec![
                    self.frame(
                        "response.custom_tool_call_input.delta",
                        &obj(vec![
                            mem("item_id", str_val(&call.item_id)),
                            mem("output_index", Value::from(call.output_index)),
                            mem("delta", str_val(&input)),
                        ]),
                    ),
                    self.frame(
                        "response.custom_tool_call_input.done",
                        &obj(vec![
                            mem("item_id", str_val(&call.item_id)),
                            mem("output_index", Value::from(call.output_index)),
                            mem("input", str_val(&input)),
                        ]),
                    ),
                ];
                (input, frames)
            } else {
                let frames = vec![self.frame(
                    "response.function_call_arguments.done",
                    &obj(vec![
                        mem("item_id", str_val(&call.item_id)),
                        mem("output_index", Value::from(call.output_index)),
                        mem("arguments", str_val(&args)),
                    ]),
                )];
                (args, frames)
            };
            out.extend(close_frames);
            let item = self.tool_item(&call, "completed", &payload);
            let output_index = call.output_index;
            self.items.push(RespStreamItem {
                output_index,
                item: item.clone(),
            });
            out.push(self.frame(
                "response.output_item.done",
                &obj(vec![
                    mem("output_index", Value::from(output_index)),
                    mem("item", item),
                ]),
            ));
        }
        let mut sorted: Vec<&RespStreamItem> = self.items.iter().collect();
        sorted.sort_by_key(|item| item.output_index);
        let output: Vec<Value> = sorted.iter().map(|item| item.item.clone()).collect();
        // Go: length/content_filter -> response.incomplete, and
        // a non-custom call closing with arguments that do not
        // parse is tool_call_arguments_incomplete (finish-reason
        // incomplete is applied first and never overwritten;
        // custom freeform input is exempt, empty args are "{}").
        let invalid_args = visible.iter().any(|index| {
            self.calls.get(index).is_some_and(|call| {
                !self.is_custom_tool(&call.name)
                    && !call.args.is_empty()
                    && parse_json(&call.args).is_none()
            })
        });
        let incomplete_reason = match self.raw_finish.as_str() {
            "length" => Some("max_output_tokens"),
            "content_filter" => Some("content_filter"),
            _ if invalid_args => Some("tool_call_arguments_incomplete"),
            _ => None,
        };
        let mut response = obj(vec![
            mem("id", str_val(&self.response_id)),
            mem("object", str_val("response")),
            mem("created_at", Value::from(self.created_at)),
            mem(
                "status",
                str_val(if incomplete_reason.is_some() {
                    "incomplete"
                } else {
                    "completed"
                }),
            ),
            mem("model", str_val(&self.model)),
            mem("output", Value::Array(output)),
            mem("parallel_tool_calls", Value::Bool(true)),
            mem(
                "usage",
                responses_usage(self.input_tokens, self.output_tokens, &self.usage_source),
            ),
        ]);
        if let Some(reason) = incomplete_reason {
            response = response.with(
                "incomplete_details",
                obj(vec![mem("reason", str_val(reason))]),
            );
        }
        out.push(self.frame(
            if incomplete_reason.is_some() {
                "response.incomplete"
            } else {
                "response.completed"
            },
            &obj(vec![mem("response", response)]),
        ));
        out
    }

    /// Emit `response.failed`.
    pub fn fail(&mut self, message: &str) -> Vec<String> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut out = self.open();
        out.push(self.frame(
            "response.failed",
            &obj(vec![mem(
                "response",
                obj(vec![
                    mem("id", str_val(&self.response_id)),
                    mem("object", str_val("response")),
                    mem("created_at", Value::from(self.created_at)),
                    mem("status", str_val("failed")),
                    mem("model", str_val(&self.model)),
                    mem("output", Value::Array(Vec::new())),
                    mem(
                        "error",
                        obj(vec![
                            mem("code", str_val("server_error")),
                            mem("message", str_val(message)),
                        ]),
                    ),
                    mem("usage", Value::Null),
                ]),
            )]),
        ));
        out
    }

    /// Go `startReasoning` @`82f140b`: the reasoning item opens
    /// exactly once per stream. After it closes, later reasoning
    /// deltas still land on the same item (no second added/part
    /// pair, no second done), matching Go's single `ReasoningID`.
    fn start_reasoning(&mut self) -> Vec<String> {
        if self.reasoning.is_some() {
            return Vec::new();
        }
        let item = RespTextItem {
            id: format!("rs_{}", base36_rand(10)),
            output_index: self.choice_index,
            // Orphan </think> text buffered before the item
            // opened is part of Go's ReasoningBuf at close.
            text: self.reasoning_buf.clone(),
            closed: false,
        };
        let out = vec![
            self.frame(
                "response.output_item.added",
                &obj(vec![
                    mem("output_index", Value::from(item.output_index)),
                    mem(
                        "item",
                        obj(vec![
                            mem("id", str_val(&item.id)),
                            mem("type", str_val("reasoning")),
                            mem("summary", Value::Array(Vec::new())),
                        ]),
                    ),
                ]),
            ),
            self.frame(
                "response.reasoning_summary_part.added",
                &obj(vec![
                    mem("item_id", str_val(&item.id)),
                    mem("output_index", Value::from(item.output_index)),
                    mem("summary_index", Value::from(0_i64)),
                    mem(
                        "part",
                        obj(vec![
                            mem("type", str_val("summary_text")),
                            mem("text", str_val("")),
                        ]),
                    ),
                ]),
            ),
        ];
        self.reasoning = Some(item);
        out
    }

    /// Go `emitReasoningDelta` @`82f140b`: unconditional once the
    /// text is non-empty — before the item ever opened (orphan
    /// `</think>`) it carries the zero id/index, and after close
    /// it still emits on the closed item.
    fn emit_reasoning_delta(&mut self, text: &str) -> Vec<String> {
        if text.is_empty() {
            return Vec::new();
        }
        self.reasoning_buf.push_str(text);
        let (id, output_index) = self
            .reasoning
            .as_ref()
            .map_or_else(|| (String::new(), 0), |r| (r.id.clone(), r.output_index));
        if let Some(r) = &mut self.reasoning {
            r.text.push_str(text);
        }
        vec![self.frame(
            "response.reasoning_summary_text.delta",
            &obj(vec![
                mem("item_id", str_val(&id)),
                mem("output_index", Value::from(output_index)),
                mem("summary_index", Value::from(0_i64)),
                mem("delta", str_val(text)),
            ]),
        )]
    }

    /// Go `translateContent` @`82f140b`: visible delta text with
    /// any inline `<think>...</think>` block split out as
    /// reasoning. Only the first `<think>` is consumed (text
    /// before it joins the reasoning), the first `</think>`
    /// closes reasoning and later ones stay in the answer, and
    /// `in_thinking` carries an unclosed block across chunks.
    fn translate_content(&mut self, delta: &Value) -> Vec<String> {
        let mut out = Vec::new();
        let (mut content, _) = content_parts(&get(delta, "content"));
        if content.is_empty() {
            return out;
        }
        if content.contains("<think>") {
            self.in_thinking = true;
            content = content.replacen("<think>", "", 1);
            out.extend(self.start_reasoning());
        }
        if content.contains("</think>") {
            let mut parts = content.splitn(2, "</think>");
            let think_part = parts.next().unwrap_or_default().to_string();
            let rest = parts.next().unwrap_or_default().to_string();
            out.extend(self.emit_reasoning_delta(&think_part));
            out.extend(self.close_reasoning());
            self.in_thinking = false;
            content = rest;
        }
        if self.in_thinking && !content.is_empty() {
            out.extend(self.emit_reasoning_delta(&content));
            return out;
        }
        if !content.is_empty() {
            // The answer starts, so thinking is over: reasoning
            // reported via fields never emits "</think>".
            out.extend(self.close_reasoning());
            out.extend(self.append_text(&content));
        }
        out
    }

    /// Go `emitTextContent`: prepend the held Markdown opener,
    /// hold back a trailing incomplete one, emit the rest.
    fn append_text(&mut self, text: &str) -> Vec<String> {
        if text.is_empty() {
            return self.emit_text_verbatim(text);
        }
        let combined = format!("{}{text}", self.msg_hold);
        let (emit, hold) = hold_markdown_boundary(&combined);
        let (emit, hold) = (emit.to_string(), hold.to_string());
        self.msg_hold = hold;
        self.emit_text_verbatim(&emit)
    }

    /// Go `emitMarkdownContent`: verbatim delta, no hold-back
    /// (close flush routes here so held bytes cannot re-hold).
    fn emit_text_verbatim(&mut self, text: &str) -> Vec<String> {
        let mut out = Vec::new();
        if self.message.as_ref().is_some_and(|m| m.closed) && text.is_empty() {
            return out;
        }
        // Text after a tool call reuses the closed message
        // item/index (Go MsgItemAdded[idx] stays set; no fresh
        // item, no second done) — parity decision 2026-12-23.
        if self.message.is_none() {
            let item = RespTextItem {
                id: format!("msg_{}", base36_rand(10)),
                output_index: self.choice_index,
                text: String::new(),
                closed: false,
            };
            out.push(self.frame(
                "response.output_item.added",
                &obj(vec![
                    mem("output_index", Value::from(item.output_index)),
                    mem(
                        "item",
                        obj(vec![
                            mem("id", str_val(&item.id)),
                            mem("type", str_val("message")),
                            mem("status", str_val("in_progress")),
                            mem("role", str_val("assistant")),
                            mem("content", Value::Array(Vec::new())),
                        ]),
                    ),
                ]),
            ));
            out.push(self.frame(
                "response.content_part.added",
                &obj(vec![
                    mem("output_index", Value::from(item.output_index)),
                    mem("content_index", Value::from(0_i64)),
                    mem("item_id", str_val(&item.id)),
                    mem(
                        "part",
                        obj(vec![
                            mem("type", str_val("output_text")),
                            mem("text", str_val("")),
                            mem("annotations", Value::Array(Vec::new())),
                        ]),
                    ),
                ]),
            ));
            self.message = Some(item);
        }
        if !text.is_empty() {
            let (id, output_index) = self
                .message
                .as_ref()
                .map_or_else(|| (String::new(), 0), |m| (m.id.clone(), m.output_index));
            if let Some(m) = &mut self.message {
                m.text.push_str(text);
            }
            out.push(self.frame(
                "response.output_text.delta",
                &obj(vec![
                    mem("item_id", str_val(&id)),
                    mem("output_index", Value::from(output_index)),
                    mem("content_index", Value::from(0_i64)),
                    mem("delta", str_val(text)),
                ]),
            ));
        }
        out
    }

    fn close_message(&mut self) -> Vec<String> {
        // Go closeMessage: flush a held Markdown opener as a
        // final delta first — a hold-only answer still gets its
        // item, and concatenated deltas equal the whole answer.
        let mut out = Vec::new();
        if !self.msg_hold.is_empty() {
            let hold = std::mem::take(&mut self.msg_hold);
            out.extend(self.emit_text_verbatim(&hold));
        }
        let Some(m) = &mut self.message else {
            return out;
        };
        if m.closed {
            return out;
        }
        m.closed = true;
        let (id, output_index, text) = (m.id.clone(), m.output_index, m.text.clone());
        let part = obj(vec![
            mem("type", str_val("output_text")),
            mem("text", str_val(&text)),
            mem("annotations", Value::Array(Vec::new())),
        ]);
        let item = obj(vec![
            mem("id", str_val(&id)),
            mem("type", str_val("message")),
            mem("status", str_val("completed")),
            mem("role", str_val("assistant")),
            mem("content", Value::Array(vec![part.clone()])),
        ]);
        self.items.push(RespStreamItem {
            output_index,
            item: item.clone(),
        });
        out.extend([
            self.frame(
                "response.output_text.done",
                &obj(vec![
                    mem("item_id", str_val(&id)),
                    mem("output_index", Value::from(output_index)),
                    mem("content_index", Value::from(0_i64)),
                    mem("text", str_val(&text)),
                ]),
            ),
            self.frame(
                "response.content_part.done",
                &obj(vec![
                    mem("output_index", Value::from(output_index)),
                    mem("content_index", Value::from(0_i64)),
                    mem("item_id", str_val(&id)),
                    mem("part", part),
                ]),
            ),
            self.frame(
                "response.output_item.done",
                &obj(vec![
                    mem("output_index", Value::from(output_index)),
                    mem("item", item),
                ]),
            ),
        ]);
        out
    }

    fn close_reasoning(&mut self) -> Vec<String> {
        let Some(r) = &mut self.reasoning else {
            return Vec::new();
        };
        if r.closed {
            return Vec::new();
        }
        r.closed = true;
        let (id, output_index, text) = (r.id.clone(), r.output_index, r.text.clone());
        let part = obj(vec![
            mem("type", str_val("summary_text")),
            mem("text", str_val(&text)),
        ]);
        let item = obj(vec![
            mem("id", str_val(&id)),
            mem("type", str_val("reasoning")),
            mem("summary", Value::Array(vec![part.clone()])),
        ]);
        self.items.push(RespStreamItem {
            output_index,
            item: item.clone(),
        });
        vec![
            self.frame(
                "response.reasoning_summary_text.done",
                &obj(vec![
                    mem("item_id", str_val(&id)),
                    mem("output_index", Value::from(output_index)),
                    mem("summary_index", Value::from(0_i64)),
                    mem("text", str_val(&text)),
                ]),
            ),
            self.frame(
                "response.reasoning_summary_part.done",
                &obj(vec![
                    mem("output_index", Value::from(output_index)),
                    mem("summary_index", Value::from(0_i64)),
                    mem("item_id", str_val(&id)),
                    mem("part", part),
                ]),
            ),
            self.frame(
                "response.output_item.done",
                &obj(vec![
                    mem("output_index", Value::from(output_index)),
                    mem("item", item),
                ]),
            ),
        ]
    }
}

// ---------- Responses -> chat stream decoder ----------

/// Translates upstream Responses SSE frames into `OpenAI`
/// `chat.completion.chunk` values. The terminal `[DONE]` marker has
/// no value representation and is not returned; `finish` emits the
/// closing chunk if the upstream hung up before
/// `response.completed`/`incomplete`.
pub struct ChatStreamDecoder {
    model: String,
    id: String,
    created: i64,
    role_sent: bool,
    saw_tool: bool,
    closed: bool,
    tool_index: HashMap<String, i64>,
    args_sent: HashMap<String, bool>,
}

impl ChatStreamDecoder {
    #[must_use]
    pub fn new(model: &str) -> Self {
        Self {
            model: model.to_string(),
            id: format!("chatcmpl_{}", base36_rand(10)),
            created: now_milli() / 1000,
            role_sent: false,
            saw_tool: false,
            closed: false,
            tool_index: HashMap::new(),
            args_sent: HashMap::new(),
        }
    }

    /// Decode one SSE frame (a bare data payload or several frames
    /// at once also work) into zero or more chat chunks.
    pub fn push(&mut self, frame: &str) -> Vec<Value> {
        let mut out = Vec::new();
        for payload in frame_payloads(frame) {
            if payload.is_empty() || payload == "[DONE]" {
                continue;
            }
            let Some(event) = parse_json(&payload) else {
                continue; // a malformed frame is not worth killing the stream
            };
            out.extend(self.handle(&event));
        }
        out
    }

    /// Close the chat stream if no terminal event arrived.
    pub fn finish(&mut self) -> Vec<Value> {
        if self.closed {
            return Vec::new();
        }
        self.closed = true;
        let finish = if self.saw_tool { "tool_calls" } else { "stop" };
        vec![self.chunk(obj(Vec::new()), str_val(finish))]
    }

    fn chunk(&self, delta: Value, finish: Value) -> Value {
        obj(vec![
            mem("id", str_val(&self.id)),
            mem("object", str_val("chat.completion.chunk")),
            mem("created", Value::from(self.created)),
            mem("model", str_val(&self.model)),
            mem(
                "choices",
                Value::Array(vec![obj(vec![
                    mem("index", Value::from(0_i64)),
                    mem("delta", delta),
                    mem("finish_reason", finish),
                ])]),
            ),
        ])
    }

    fn with_role(&mut self, delta: Value) -> Value {
        if self.role_sent {
            return delta;
        }
        self.role_sent = true;
        let mut out = vec![mem("role", str_val("assistant"))];
        for (k, v) in members(&delta) {
            if k != "role" {
                out.push((k, v));
            }
        }
        obj(out)
    }

    fn handle(&mut self, event: &Value) -> Vec<Value> {
        match str_or(&get(event, "type"), "") {
            "response.output_text.delta" => {
                if let Some(s) = as_str(&get(event, "delta"))
                    && !s.is_empty()
                {
                    let delta = self.with_role(obj(vec![mem("content", str_val(s))]));
                    return vec![self.chunk(delta, Value::Null)];
                }
                Vec::new()
            }
            "response.output_item.added" => {
                let item = get(event, "item");
                if str_or(&get(&item, "type"), "") != "function_call" {
                    return Vec::new();
                }
                let index = i64::try_from(self.tool_index.len()).unwrap_or(i64::MAX);
                let key = output_index_key(event);
                self.tool_index.insert(key.clone(), index);
                self.saw_tool = true;
                let upfront = str_or(&get(&item, "arguments"), "").to_string();
                if !upfront.is_empty() {
                    self.args_sent.insert(key, true);
                }
                let id = coalesce(
                    coalesce(get(&item, "call_id"), get(&item, "id")),
                    str_val(&format!("call_{}", base36_rand(10))),
                );
                let delta = obj(vec![mem(
                    "tool_calls",
                    Value::Array(vec![obj(vec![
                        mem("index", Value::from(index)),
                        mem("id", id),
                        mem("type", str_val("function")),
                        mem(
                            "function",
                            obj(vec![
                                mem("name", coalesce(get(&item, "name"), str_val("tool"))),
                                mem("arguments", str_val(&upfront)),
                            ]),
                        ),
                    ])]),
                )]);
                let delta = self.with_role(delta);
                vec![self.chunk(delta, Value::Null)]
            }
            "response.function_call_arguments.delta" => {
                let key = output_index_key(event);
                let Some(&index) = self.tool_index.get(&key) else {
                    return Vec::new();
                };
                let Some(delta) = as_str(&get(event, "delta")).map(str::to_string) else {
                    return Vec::new();
                };
                self.args_sent.insert(key, true);
                vec![self.tool_args_chunk(index, &delta)]
            }
            "response.function_call_arguments.done" | "response.output_item.done" => {
                let key = output_index_key(event);
                let Some(&index) = self.tool_index.get(&key) else {
                    return Vec::new();
                };
                if self.args_sent.get(&key).copied().unwrap_or(false) {
                    return Vec::new();
                }
                let mut whole = str_or(&get(event, "arguments"), "").to_string();
                if whole.is_empty() && as_str(&get(event, "arguments")).is_none() {
                    whole = str_or(&get(&get(event, "item"), "arguments"), "").to_string();
                }
                if whole.is_empty() {
                    return Vec::new();
                }
                self.args_sent.insert(key, true);
                vec![self.tool_args_chunk(index, &whole)]
            }
            "response.completed" | "response.incomplete" => {
                if self.closed {
                    return Vec::new();
                }
                self.closed = true;
                let finish = if self.saw_tool {
                    "tool_calls"
                } else if str_or(&get(event, "type"), "") == "response.incomplete" {
                    "length"
                } else {
                    "stop"
                };
                let mut final_chunk = self.chunk(obj(Vec::new()), str_val(finish));
                let usage = get(&get(event, "response"), "usage");
                if truthy(&usage) {
                    final_chunk = with(&final_chunk, "usage", chat_usage(&usage));
                }
                vec![final_chunk]
            }
            // response.created / in_progress / content_part.* /
            // reasoning / ping carry nothing chat expresses.
            _ => Vec::new(),
        }
    }

    fn tool_args_chunk(&self, index: i64, args: &str) -> Value {
        self.chunk(
            obj(vec![mem(
                "tool_calls",
                Value::Array(vec![obj(vec![
                    mem("index", Value::from(index)),
                    mem("function", obj(vec![mem("arguments", str_val(args))])),
                ])]),
            )]),
            Value::Null,
        )
    }
}

fn output_index_key(event: &Value) -> String {
    let oi = get(event, "output_index");
    if is_undef(&oi) {
        "undefined".to_string()
    } else {
        js_stringify(&oi)
    }
}

/// Responses usage `{input_tokens, output_tokens, ...}` -> chat
/// usage `{prompt_tokens, completion_tokens, ...}`.
fn chat_usage(usage: &Value) -> Value {
    let in_tok = coalesce(get(usage, "input_tokens"), Value::from(0_i64));
    let out_tok = coalesce(get(usage, "output_tokens"), Value::from(0_i64));
    let mut total = get(usage, "total_tokens");
    if crate::responses::nullish(&total) {
        let sum = num_val(&in_tok) + num_val(&out_tok);
        #[allow(clippy::float_cmp)] // exact trunc check, as the original
        let integral = sum == sum.trunc();
        total = if integral {
            Value::from(go_int64(sum))
        } else {
            Value::float_js(sum)
        };
    }
    let mut out = obj(vec![
        mem("prompt_tokens", in_tok),
        mem("completion_tokens", out_tok),
        mem("total_tokens", total),
    ]);
    let cached = coalesce(
        get(&get(usage, "input_tokens_details"), "cached_tokens"),
        get(&get(usage, "prompt_tokens_details"), "cached_tokens"),
    );
    if is_num(&cached) {
        out = with(
            &out,
            "prompt_tokens_details",
            obj(vec![mem("cached_tokens", cached)]),
        );
    }
    out
}

// ---------- chat tool-call filter ----------

/// Go `encoding/json` map shape: objects dedupe last-wins, numbers
/// are `float64`. `None` where `json.Unmarshal` into
/// `map[string]any` would error (including an overflowing number
/// literal anywhere in the payload).
fn go_any(value: &Value) -> Option<Value> {
    match value {
        Value::Null | Value::Bool(_) | Value::String(_) => Some(value.clone()),
        Value::Undefined => Some(Value::Null),
        Value::Number(literal) => {
            let f: f64 = literal.parse().ok()?;
            if !f.is_finite() {
                return None;
            }
            Some(Value::Number(format_go_float(f)))
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(go_any(item)?);
            }
            Some(Value::Array(out))
        }
        Value::Object(members) => {
            let mut out: Vec<(String, Value)> = Vec::new();
            for (k, v) in members {
                let v = go_any(v)?;
                if let Some(slot) = out.iter_mut().find(|(key, _)| key == k) {
                    slot.1 = v;
                } else {
                    out.push((k.clone(), v));
                }
            }
            Some(Value::Object(out))
        }
    }
}

/// Go `encoding/json.Marshal` of a `map[string]any` value: keys
/// sorted, HTML escaping (`<`, `>`, `&`, U+2028/U+2029), `float64`
/// number formatting.
fn go_json_marshal(value: &Value) -> String {
    let mut out = String::new();
    go_json_write(value, &mut out);
    out
}

fn go_json_write(value: &Value, out: &mut String) {
    match value {
        Value::Null | Value::Undefined => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        // Numbers here are already Go-formatted literals (go_any /
        // indexValue / envelope fallbacks).
        Value::Number(literal) => out.push_str(literal),
        Value::String(s) => go_json_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                go_json_write(item, out);
            }
            out.push(']');
        }
        Value::Object(members) => {
            let mut sorted: Vec<&(String, Value)> = members.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            out.push('{');
            for (i, (k, v)) in sorted.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                go_json_string(k, out);
                out.push(':');
                go_json_write(v, out);
            }
            out.push('}');
        }
    }
}

fn go_json_string(s: &str, out: &mut String) {
    use std::fmt::Write as _;
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ChatCallIndex {
    bits: u64,
    present: bool,
}

impl ChatCallIndex {
    fn absent() -> Self {
        Self {
            bits: 0,
            present: false,
        }
    }
    fn of(value: f64) -> Self {
        // Go float map keys: +0 and -0 are the same key.
        let value = if value == 0.0 { 0.0 } else { value };
        Self {
            bits: value.to_bits(),
            present: true,
        }
    }
    fn value(self) -> f64 {
        f64::from_bits(self.bits)
    }
}

struct BridgedChatCall {
    id: Option<String>,
    name: String,
    args: String,
    rename: bool,
}

/// Filters a raw chat SSE stream: tool calls the caller never
/// declared are buffered and bridged onto the caller's own tools
/// when possible, dropped when the caller declared no tools, and
/// forwarded as-is otherwise. A `finish_reason` of `"tool_calls"`
/// with nothing forwarded becomes `"stop"`.
pub struct ChatToolCallFilter {
    tools: Option<CallerTools>,
    verdict: HashMap<ChatCallIndex, bool>,
    bridged: HashMap<ChatCallIndex, BridgedChatCall>,
    order: Vec<ChatCallIndex>,
    forwarded: bool,
    envelope: Vec<(String, Value)>,
}

impl ChatToolCallFilter {
    #[must_use]
    pub fn new(tools: Option<CallerTools>) -> Self {
        Self {
            tools,
            verdict: HashMap::new(),
            bridged: HashMap::new(),
            order: Vec::new(),
            forwarded: false,
            envelope: Vec::new(),
        }
    }

    fn envelope_field(&self, key: &str, fallback: Value) -> Value {
        match self.envelope.iter().find(|(k, _)| k == key) {
            Some((_, v)) if *v != Value::Null => v.clone(),
            _ => fallback,
        }
    }

    fn flush_bridged(&mut self) -> String {
        if self.order.is_empty() {
            return String::new();
        }
        let mut tool_calls: Vec<Value> = Vec::new();
        for index in self.order.clone() {
            let Some(b) = self.bridged.get(&index) else {
                continue;
            };
            let id = if let Some(id) = &b.id {
                id.clone()
            } else {
                let label = if index.present {
                    go_int64(index.value()).to_string()
                } else {
                    "undefined".to_string()
                };
                format!("call_{label}_{}", now_base36())
            };
            let args = b.args.clone();
            let call = self.tools.as_ref().and_then(|tools| {
                if b.rename {
                    tools.own_args(&b.name, &args)
                } else {
                    tools.bridge(&b.name, &args, &id)
                }
            });
            let (name, arguments) = match call {
                Some(call) => (call.name, call.arguments),
                None => (
                    b.name.clone(),
                    if args.is_empty() {
                        "{}".to_string()
                    } else {
                        args
                    },
                ),
            };
            let mut entry = vec![
                mem("id", str_val(&id)),
                mem("type", str_val("function")),
                mem(
                    "function",
                    obj(vec![
                        mem("name", str_val(&name)),
                        mem("arguments", str_val(&arguments)),
                    ]),
                ),
            ];
            if index.present {
                entry.push(mem("index", index_value(index.value())));
            }
            tool_calls.push(obj(entry));
        }
        self.bridged.clear();
        self.order.clear();
        self.forwarded = true;
        let payload = obj(vec![
            mem("id", self.envelope_field("id", str_val("chatcmpl-bridge"))),
            mem("object", str_val("chat.completion.chunk")),
            mem(
                "created",
                self.envelope_field("created", Value::from(now_milli() / 1000)),
            ),
            mem("model", self.envelope_field("model", str_val(""))),
            mem(
                "choices",
                Value::Array(vec![obj(vec![
                    mem("index", Value::from(0_i64)),
                    mem(
                        "delta",
                        obj(vec![mem("tool_calls", Value::Array(tool_calls))]),
                    ),
                    mem("finish_reason", Value::Null),
                ])]),
            ),
        ]);
        format!("data: {}\n\n", go_json_marshal(&payload))
    }

    /// Emit any buffered bridged calls at end of stream.
    /// `rewrite_frame` already flushes on `[DONE]` and on a
    /// finish-reason frame, so this is usually empty.
    pub fn flush(&mut self) -> String {
        self.flush_bridged()
    }

    /// Filter one SSE frame (with or without its trailing blank
    /// line). Unchanged frames come back byte-identical; a flushed
    /// bridged call may prefix the returned frame.
    #[allow(clippy::too_many_lines)] // one recorded filter pass
    pub fn rewrite_frame(&mut self, frame: &str) -> String {
        let line = frame.trim_start_matches([' ', '\t', '\r', '\n']);
        let Some(rest) = line.strip_prefix("data:") else {
            return frame.to_string();
        };
        let payload = rest.trim_matches(|c: char| c.is_whitespace());
        if payload == "[DONE]" {
            return format!("{}{frame}", self.flush_bridged());
        }
        if payload.is_empty() {
            return frame.to_string();
        }
        // Fast path: a plain content/reasoning delta needs no
        // filtering; only tool_calls and finish frames can change.
        if !payload.contains("\"tool_calls\"")
            && !payload.contains("\"finish_reason\":\"")
            && !payload.contains("\"finish_reason\": \"")
        {
            return frame.to_string();
        }
        let Some(parsed) = parse_json(payload) else {
            return frame.to_string();
        };
        let Some(mut root) = go_any(&parsed) else {
            return frame.to_string();
        };
        if !is_obj(&root) || is_undef(&root) {
            return frame.to_string();
        }
        if js_truthy_any(&get(&root, "id")) || js_truthy_any(&get(&root, "model")) {
            self.envelope = vec![
                mem("id", get(&root, "id")),
                mem("model", get(&root, "model")),
                mem("created", get(&root, "created")),
            ];
            // Missing members are nil in the Go map; get() yields
            // undefined, which envelope_field must treat as absent.
            for (_, v) in &mut self.envelope {
                if is_undef(v) {
                    *v = Value::Null;
                }
            }
        }
        let choices = get(&root, "choices");
        if !is_arr(&choices) || items(&choices).is_empty() {
            return frame.to_string();
        }
        let choice = items(&choices)[0].clone();
        if !is_obj(&choice) || is_undef(&choice) {
            return frame.to_string();
        }
        let mut changed = false;
        let mut new_choice = choice.clone();

        let delta = get(&choice, "delta");
        if is_obj(&delta) && !is_undef(&delta) {
            let calls = get(&delta, "tool_calls");
            if is_arr(&calls) {
                let calls = items(&calls);
                let mut kept: Vec<Value> = Vec::new();
                for raw in &calls {
                    let tc = if is_obj(raw) && !is_undef(raw) {
                        Some(raw.clone())
                    } else {
                        None
                    };
                    let mut index = ChatCallIndex::absent();
                    let mut function: Option<Value> = None;
                    if let Some(tc) = &tc {
                        if let Some(n) = get(tc, "index").as_f64()
                            && is_num(&get(tc, "index"))
                        {
                            index = ChatCallIndex::of(n);
                        }
                        let f = get(tc, "function");
                        if is_obj(&f) && !is_undef(&f) {
                            function = Some(f);
                        }
                    }
                    if let Some(function) = &function
                        && let Some(name) = as_str(&get(function, "name"))
                    {
                        let name = name.to_string();
                        if !self.verdict.contains_key(&index) {
                            let own = self.tools.as_ref().is_some_and(|t| t.has(&name));
                            let rename = own
                                && self
                                    .tools
                                    .as_ref()
                                    .is_some_and(|t| t.rename_own_args(&name));
                            self.verdict.insert(index, own && !rename);
                            let has_translate = if rename {
                                true
                            } else if own {
                                false
                            } else {
                                self.tools.as_ref().is_some_and(|t| t.has_bridge(&name))
                            };
                            if has_translate {
                                let id = tc
                                    .as_ref()
                                    .and_then(|tc| as_str(&get(tc, "id")).map(str::to_string));
                                self.bridged.insert(
                                    index,
                                    BridgedChatCall {
                                        id,
                                        name,
                                        args: String::new(),
                                        rename,
                                    },
                                );
                                self.order.push(index);
                            } else if !own && self.tools.as_ref().is_some_and(CallerTools::any) {
                                self.verdict.insert(index, true);
                            }
                        }
                    }
                    if let Some(b) = self.bridged.get_mut(&index)
                        && let Some(function) = &function
                        && let Some(args) = as_str(&get(function, "arguments"))
                    {
                        b.args.push_str(args);
                    }
                    match self.verdict.get(&index) {
                        None | Some(true) => kept.push(raw.clone()),
                        Some(false) => {}
                    }
                }
                if !kept.is_empty() {
                    self.forwarded = true;
                }
                if kept.len() != calls.len() {
                    changed = true;
                    let mut new_delta = delta.clone();
                    if kept.is_empty() {
                        if let Value::Object(members) = &mut new_delta {
                            members.retain(|(k, _)| k != "tool_calls");
                        }
                    } else {
                        new_delta = with(&new_delta, "tool_calls", Value::Array(kept));
                    }
                    new_choice = with(&new_choice, "delta", new_delta);
                }
            }
        }

        let mut prefix = String::new();
        let finish_reason = get(&choice, "finish_reason");
        if js_truthy_any(&finish_reason) {
            prefix = self.flush_bridged();
            if !prefix.is_empty() && finish_reason != str_val("tool_calls") {
                new_choice = with(&new_choice, "finish_reason", str_val("tool_calls"));
                changed = true;
            }
        }
        if get(&new_choice, "finish_reason") == str_val("tool_calls") && !self.forwarded {
            new_choice = with(&new_choice, "finish_reason", str_val("stop"));
            changed = true;
        }
        if !changed {
            return format!("{prefix}{frame}");
        }
        let mut new_choices = items(&choices);
        new_choices[0] = new_choice;
        root = with(&root, "choices", Value::Array(new_choices));
        format!("{prefix}data: {}\n\n", go_json_marshal(&root))
    }
}

fn index_value(v: f64) -> Value {
    let i = go_int64(v);
    #[allow(clippy::cast_precision_loss, clippy::float_cmp)] // Go exact index check
    if v == i as f64 {
        Value::from(i)
    } else {
        Value::Number(format_go_float(v))
    }
}

/// `jsTruthy` over a Go `any` value: arrays/objects are truthy,
/// numbers are truthy when non-zero (an overflowing literal never
/// reaches here — unmarshal rejects it).
fn js_truthy_any(value: &Value) -> bool {
    match value {
        Value::Null | Value::Undefined => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(_) => num_val(value) != 0.0,
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(delta: &str, finish: &str) -> Value {
        Value::parse(&format!(
            r#"{{"id":"chatcmpl-1","choices":[{{"delta":{delta},"finish_reason":{finish}}}]}}"#
        ))
        .expect("parse")
    }

    #[test]
    fn anthropic_and_responses_encoders() {
        let mut enc = AnthropicEncoder::new("m", None);
        let mut frames = enc.start();
        frames.extend(enc.push(&chunk(r#"{"content":"hi"}"#, "null")));
        frames.extend(enc.push(&chunk("{}", "\"stop\"")));
        frames.extend(enc.finish());
        let joined = frames.concat();
        assert!(joined.contains("message_start"), "{joined}");
        assert!(joined.contains("text_delta"), "{joined}");

        let mut enc = ResponsesEncoder::new("m", None);
        let mut frames = enc.push(&chunk(r#"{"content":"hi"}"#, "null"));
        frames.extend(enc.finish());
        let joined = frames.concat();
        assert!(joined.contains("response.created"), "{joined}");
        assert!(joined.contains("response.completed"), "{joined}");
        assert!(joined.contains(r#""sequence_number":1"#), "{joined}");

        let mut enc = ResponsesEncoder::new("m", None);
        let mut frames = enc.push(&chunk(r#"{"content":"hi"}"#, "\"length\""));
        frames.extend(enc.finish());
        let joined = frames.concat();
        assert!(joined.contains("response.incomplete"), "{joined}");
        assert!(joined.contains("max_output_tokens"), "{joined}");
    }

    #[test]
    fn anthropic_stream_tr6_matches_go() {
        // TR6 (Go response_stream.go/response_blocks.go @82f140b,
        // recorded 250/250): tool fragments buffer and flush as
        // one sanitized delta + stop at finish; DSML never leaks
        // raw; terminal usage splits cache and freezes once the
        // finish+usage pair is known; caller-tools bridging is
        // preserved after the visible tools.
        fn run(tools: Option<CallerTools>, chunks: &[&str]) -> String {
            let mut enc = AnthropicEncoder::new("", tools);
            let mut frames = Vec::new();
            for raw in chunks {
                frames.extend(enc.push(&Value::parse(raw).expect("parse")));
            }
            frames.extend(enc.finish());
            frames.concat()
        }
        // Buffered + sanitized: no fragment deltas during push.
        let joined = run(
            None,
            &[
                r#"{"id":"chatcmpl-1","model":"m","choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"Read","arguments":"{\"file_path\":\"/a\",\"limit\":"}}]},"finish_reason":null}]}"#,
                r#"{"id":"chatcmpl-1","model":"m","choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"99999}"}}]},"finish_reason":null}]}"#,
                r#"{"id":"chatcmpl-1","model":"m","choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            ],
        );
        assert_eq!(joined.matches("input_json_delta").count(), 1, "{joined}");
        assert!(joined.contains(r#""limit\":2000"#), "{joined}");
        // DSML split tag: prose streams, invoke promotes, no leak.
        let joined = run(
            None,
            &[
                r#"{"id":"chatcmpl-1","model":"m","choices":[{"delta":{"content":"pre <|DS"},"finish_reason":null}]}"#,
                r#"{"id":"chatcmpl-1","model":"m","choices":[{"delta":{"content":"ML| invoke name=\"Bash\"><|DSML| parameter name=\"command\">ls</|DSML| parameter></|DSML| invoke> post"},"finish_reason":null}]}"#,
                r#"{"id":"chatcmpl-1","model":"m","choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            ],
        );
        assert!(!joined.contains("DSML| invoke"), "{joined}");
        assert!(joined.contains(r#""id":"dsml-"#), "{joined}");
        assert!(joined.contains(r#""text":"pre ""#), "{joined}");
        // Trailing usage closes with cache split; later usage frozen out.
        let joined = run(
            None,
            &[
                r#"{"id":"chatcmpl-1","model":"m","choices":[{"delta":{"content":"hi"},"finish_reason":null}]}"#,
                r#"{"id":"chatcmpl-1","model":"m","choices":[{"delta":{},"finish_reason":"stop"}]}"#,
                r#"{"id":"chatcmpl-1","model":"m","choices":[],"usage":{"prompt_tokens":33,"completion_tokens":4,"cached_tokens":3}}"#,
                r#"{"id":"chatcmpl-1","model":"m","choices":[],"usage":{"prompt_tokens":99,"completion_tokens":9}}"#,
            ],
        );
        assert!(joined.contains(r#""input_tokens":30"#), "{joined}");
        assert!(
            joined.contains(r#""cache_read_input_tokens":3"#),
            "{joined}"
        );
        assert!(!joined.contains(r#""input_tokens":99"#), "{joined}");
        // Bridged dropped call (shell -> declared bash) flushes
        // after visible tools with sanitized args.
        let body = Value::parse(
            r#"{"tools":[{"type":"function","function":{"name":"bash","parameters":{"type":"object","properties":{"command":{"type":"string"}}}}},{"type":"function","function":{"name":"Read","parameters":{"type":"object","properties":{"file_path":{"type":"string"}}}}}]}"#,
        )
        .expect("parse");
        let tools = CallerTools::from_body(&body).expect("tools");
        let joined = run(
            Some(tools),
            &[
                r#"{"id":"chatcmpl-1","model":"m","choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"shell","arguments":"{\"command\":\"ls\"}"}},{"index":1,"id":"call_2","function":{"name":"Read","arguments":"{\"file_path\":\"/a\"}"}}]},"finish_reason":null}]}"#,
                r#"{"id":"chatcmpl-1","model":"m","choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            ],
        );
        let read_at = joined.find(r#""name":"Read""#).expect("read");
        let bash_at = joined.find(r#""name":"bash""#).expect("bash");
        assert!(read_at < bash_at, "{joined}");
        assert!(joined.contains(r#""stop_reason":"tool_use""#), "{joined}");
    }

    #[test]
    fn responses_lazy_created_matches_go() {
        // Go TranslateOpenAIToResponses @82f140b: usage-only /
        // empty-choices chunks emit nothing; first choice chunk
        // opens with resp_<chunk id>, created carries
        // background/error/output, in_progress minimal.
        let mut enc = ResponsesEncoder::new("m", None);
        assert_eq!(enc.start().len(), 0);
        let usage_only = Value::parse(
            r#"{"id":"chatcmpl-9","choices":[],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#,
        )
        .expect("parse");
        assert_eq!(enc.push(&usage_only).len(), 0);
        let frames = enc.push(&chunk(r#"{"content":"hi"}"#, "null"));
        let joined = frames.concat();
        assert!(joined.contains(r#""id":"resp_chatcmpl-1""#), "{joined}");
        assert!(joined.contains(r#""background":false"#), "{joined}");
        assert!(joined.contains(r#""error":null"#), "{joined}");
        assert!(!joined.contains(r#""model""#), "{joined}");
        assert!(!joined.contains(r#""usage""#), "{joined}");
        // Empty stream flush: terminal only, no created.
        let mut enc = ResponsesEncoder::new("m", None);
        let joined = enc.finish().concat();
        assert!(!joined.contains("response.created"), "{joined}");
        assert!(joined.contains("response.completed"), "{joined}");
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one case table
    fn responses_reasoning_precedence_and_think_split_match_go() {
        // Go extractReasoningText + translateContent
        // (responses_stream.go / response_usage.go /
        // response_content.go) @82f140b, traced case by case:
        // one reasoning source wins, <think> splits out of
        // content across chunks, the reasoning item is
        // single-shot. Each case is (deltas, reasoning deltas,
        // text deltas) in emission order.
        fn run(deltas: &[&str]) -> (Vec<String>, Vec<String>, String) {
            let mut enc = ResponsesEncoder::new("m", None);
            let mut frames = Vec::new();
            for delta in deltas {
                frames.extend(enc.push(&chunk(delta, "null")));
            }
            frames.extend(enc.finish());
            let (mut reasoning, mut text) = (Vec::new(), Vec::new());
            for frame in &frames {
                let Some(data) = frame.lines().find_map(|l| l.strip_prefix("data: ")) else {
                    continue;
                };
                let Ok(event) = Value::parse(data) else {
                    continue;
                };
                let delta = str_or(&get(&event, "delta"), "").to_string();
                match str_or(&get(&event, "type"), "") {
                    "response.reasoning_summary_text.delta" => reasoning.push(delta),
                    "response.output_text.delta" => text.push(delta),
                    _ => {}
                }
            }
            (reasoning, text, frames.concat())
        }
        let cases: &[(&[&str], &[&str], &[&str])] = &[
            // Precedence: reasoning_content > reason_result >
            // reasoning > reasoning_details > content thinking.
            (
                &[
                    r#"{"reasoning_content":"RC","reason_result":"RR","reasoning":"R","reasoning_details":[{"text":"DT"}],"content":[{"type":"thinking","thinking":"T"},{"type":"text","text":"A"}]}"#,
                ],
                &["RC"],
                &["A"],
            ),
            (
                &[
                    r#"{"reason_result":"RR","reasoning":"R","reasoning_details":[{"text":"DT"}],"content":[{"type":"thinking","thinking":"T"},{"type":"text","text":"A"}]}"#,
                ],
                &["RR"],
                &["A"],
            ),
            (
                &[
                    r#"{"reasoning":"R","reasoning_details":[{"text":"DT"}],"content":[{"type":"thinking","thinking":"T"},{"type":"text","text":"A"}]}"#,
                ],
                &["R"],
                &["A"],
            ),
            // Details: text else content per entry, bare string
            // is text, non-string text falls to content, junk
            // entries contribute nothing; content thinking loses.
            (
                &[
                    r#"{"reasoning_details":[{"text":"DT","content":"DC"},"bare",{"content":"DC2"},{"text":"","content":"DC3"},42,{"text":42,"content":"DC4"}],"content":[{"type":"thinking","thinking":"T"},{"type":"text","text":"A"}]}"#,
                ],
                &["DTbareDC2DC3DC4"],
                &["A"],
            ),
            // Empty details fall through to content thinking.
            (
                &[
                    r#"{"reasoning_details":[{},""],"content":[{"type":"thinking","thinking":"T"},{"type":"text","text":"A"}]}"#,
                ],
                &["T"],
                &["A"],
            ),
            // Empty legacy fields fall through too.
            (
                &[
                    r#"{"reasoning_content":"","reason_result":"","reasoning":"","reasoning_details":[],"content":[{"type":"thinking","thinking":"T"},{"type":"text","text":"A"}]}"#,
                ],
                &["T"],
                &["A"],
            ),
            // Thinking-part shapes: string verbatim (empty string
            // still wins over text), array joins string/{text}
            // entries, non-string/array falls back to text; only
            // text parts are visible.
            (
                &[
                    r#"{"content":[{"type":"thinking","thinking":"s1"},{"type":"thinking","thinking":["a",{"text":"b"},{"thinking":"x"},42,"c"]},{"type":"thinking","text":"t1"},{"type":"thinking","thinking":"","text":"ignored"},{"type":"thinking","thinking":42,"text":"t2"},{"type":"text","text":"A"},{"type":"other","text":"no"},"bare",{"type":"text","text":42}]}"#,
                ],
                &["s1abct1t2"],
                &["A"],
            ),
            // Array content text parts join into one delta.
            (
                &[r#"{"content":[{"type":"text","text":"he"},{"type":"text","text":"llo"}]}"#],
                &[],
                &["hello"],
            ),
            // Think-split, single chunk and across chunks.
            (
                &[r#"{"content":"<think>abc</think>answer"}"#],
                &["abc"],
                &["answer"],
            ),
            (
                &[
                    r#"{"content":"<think>ab"}"#,
                    r#"{"content":"cd"}"#,
                    r#"{"content":"ef</think>ans"}"#,
                    r#"{"content":"wer"}"#,
                ],
                &["ab", "cd", "ef"],
                &["ans", "wer"],
            ),
            // Text before <think> joins the reasoning (only the
            // tag is consumed).
            (
                &[r#"{"content":"pre<think>abc</think>post"}"#],
                &["preabc"],
                &["post"],
            ),
            // Orphan </think>: delta on the zero id, no item.
            (
                &[r#"{"content":"abc</think>answer"}"#],
                &["abc"],
                &["answer"],
            ),
            // Orphan text stays in the buffer: a later think
            // block's done carries both (asserted below).
            (
                &[
                    r#"{"content":"abc</think>ans"}"#,
                    r#"{"content":"<think>def</think>more"}"#,
                ],
                &["abc", "def"],
                &["ans", "more"],
            ),
            // Only the first </think> closes; later ones are
            // answer text. Only the first <think> is consumed.
            (
                &[r#"{"content":"<think>a</think>b</think>c"}"#],
                &["a"],
                &["b</think>c"],
            ),
            (
                &[r#"{"content":"<think>a<think>b</think>c"}"#],
                &["a<think>b"],
                &["c"],
            ),
            // Bare <think> opens the item, delta follows later;
            // bare </think> closes with no extra delta.
            (
                &[r#"{"content":"<think>"}"#, r#"{"content":"x</think>y"}"#],
                &["x"],
                &["y"],
            ),
            (
                &[r#"{"content":"<think>a"}"#, r#"{"content":"</think>ans"}"#],
                &["a"],
                &["ans"],
            ),
            // Field reasoning and think-split in one chunk: field
            // delta first, then the split delta, then the answer.
            (
                &[r#"{"reasoning_content":"RC","content":"<think>T</think>A"}"#],
                &["RC", "T"],
                &["A"],
            ),
            // Reasoning field inside an open think block: all
            // reasoning, in chunk order.
            (
                &[
                    r#"{"content":"<think>a"}"#,
                    r#"{"reasoning_content":"F","content":"b"}"#,
                    r#"{"content":"c</think>ans"}"#,
                ],
                &["a", "F", "b", "c"],
                &["ans"],
            ),
            // Single-shot item: a second think block (or field)
            // after the answer deltas on the closed item, with
            // no second added/done (asserted below).
            (
                &[
                    r#"{"content":"<think>a</think>ans"}"#,
                    r#"{"content":"<think>b</think>more"}"#,
                ],
                &["a", "b"],
                &["ans", "more"],
            ),
            (
                &[
                    r#"{"reasoning_content":"a","content":"ans"}"#,
                    r#"{"reasoning_content":"b","content":"more"}"#,
                ],
                &["a", "b"],
                &["ans", "more"],
            ),
        ];
        for (deltas, want_reasoning, want_text) in cases {
            let (reasoning, text, joined) = run(deltas);
            assert_eq!(&reasoning, want_reasoning, "{deltas:?}\n{joined}");
            assert_eq!(&text, want_text, "{deltas:?}\n{joined}");
        }
        // Orphan </think> delta carries the zero item id and
        // opens no reasoning item.
        let (_, _, joined) = run(&[r#"{"content":"abc</think>answer"}"#]);
        assert!(
            joined.contains(r#""item_id":"","output_index":0"#),
            "{joined}"
        );
        assert!(!joined.contains(r#""type":"reasoning""#), "{joined}");
        // Orphan buffer folds into the later item's done text.
        let (_, _, joined) = run(&[
            r#"{"content":"abc</think>ans"}"#,
            r#"{"content":"<think>def</think>more"}"#,
        ]);
        assert!(
            joined.contains(r#""type":"response.reasoning_summary_text.done""#)
                && joined.contains(r#""text":"abcdef""#),
            "{joined}"
        );
        // Second think block: exactly one reasoning item added
        // and one done, carrying only the first block.
        let (_, _, joined) = run(&[
            r#"{"content":"<think>a</think>ans"}"#,
            r#"{"content":"<think>b</think>more"}"#,
        ]);
        assert_eq!(joined.matches(r#""summary":[]"#).count(), 1, "{joined}");
        assert_eq!(
            joined
                .matches(r#""type":"response.reasoning_summary_text.done""#)
                .count(),
            1,
            "{joined}"
        );
        assert!(joined.contains(r#""text":"a""#), "{joined}");
        // Reasoning closes before the answer delta starts.
        let (_, _, joined) = run(&[r#"{"reasoning_content":"RC","content":"A"}"#]);
        let done = joined.find("reasoning_summary_text.done").expect("done");
        let answer = joined.find("response.output_text.delta").expect("answer");
        assert!(done < answer, "{joined}");
    }

    #[test]
    fn responses_usage_details_match_go() {
        // Exact strings recorded from Go `toResponsesUsage` @ 82f140b.
        let cases = [
            (
                r#"{"prompt_tokens":110,"completion_tokens":7}"#,
                r#"{"input_tokens":110,"output_tokens":7,"total_tokens":117,"prompt_tokens":0,"completion_tokens":0,"cached_tokens":0,"cache_read_input_tokens":0}"#,
            ),
            (
                r#"{"prompt_tokens":110,"completion_tokens":7,"cached_tokens":100,"completion_tokens_details":{"reasoning_tokens":3}}"#,
                r#"{"input_tokens":110,"output_tokens":7,"total_tokens":117,"prompt_tokens":0,"completion_tokens":0,"input_tokens_details":{"cached_tokens":100,"cache_creation_tokens":0,"cache_write_tokens":0,"cache_creation_5m_input_tokens":0,"cache_creation_1h_input_tokens":0},"output_tokens_details":{"reasoning_tokens":3},"cached_tokens":0,"cache_read_input_tokens":0}"#,
            ),
            (
                r#"{"prompt_tokens":110,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":64,"cache_creation_tokens":20,"cache_creation_in_prompt":false},"completion_tokens_details":{"reasoning_tokens":3}}"#,
                r#"{"input_tokens":130,"output_tokens":7,"total_tokens":137,"prompt_tokens":0,"completion_tokens":0,"input_tokens_details":{"cached_tokens":64,"cache_creation_tokens":20,"cache_write_tokens":0,"cache_creation_in_prompt":true,"cache_creation_5m_input_tokens":0,"cache_creation_1h_input_tokens":0},"output_tokens_details":{"reasoning_tokens":3},"cached_tokens":0,"cache_read_input_tokens":0}"#,
            ),
            (
                r#"{"prompt_tokens":110,"completion_tokens":7,"prompt_tokens_details":{"cache_write_tokens":24}}"#,
                r#"{"input_tokens":110,"output_tokens":7,"total_tokens":117,"prompt_tokens":0,"completion_tokens":0,"input_tokens_details":{"cached_tokens":0,"cache_creation_tokens":24,"cache_write_tokens":0,"cache_creation_in_prompt":true,"cache_creation_5m_input_tokens":0,"cache_creation_1h_input_tokens":0},"cached_tokens":0,"cache_read_input_tokens":0}"#,
            ),
            (
                r#"{"prompt_tokens":110,"completion_tokens":7,"input_tokens_details":{"cached_tokens":64}}"#,
                r#"{"input_tokens":110,"output_tokens":7,"total_tokens":117,"prompt_tokens":0,"completion_tokens":0,"cached_tokens":0,"cache_read_input_tokens":0}"#,
            ),
        ];
        for (usage, want) in cases {
            let mut enc = ResponsesEncoder::new("m", None);
            let chunk = Value::parse(&format!(
                r#"{{"choices":[{{"delta":{{"content":"hi"}},"finish_reason":"stop"}}],"usage":{usage}}}"#
            ))
            .expect("parse");
            let mut frames = enc.push(&chunk);
            frames.extend(enc.finish());
            let joined = frames.concat();
            assert!(
                joined.contains(&format!(r#""usage":{want}"#)),
                "{usage}\n{joined}"
            );
        }
    }

    #[test]
    fn responses_custom_tool_events() {
        // Go emitToolCall/closeToolCall: no argument deltas, one
        // input delta+done at close with the envelope unwrapped,
        // ctc_ item id, custom_tool_call in terminal output.
        let mut enc = ResponsesEncoder::new("m", None);
        enc.set_custom_tool_names(&["exec".to_string()]);
        let mut frames = enc.push(&chunk(
            r#"{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"exec","arguments":"{\"inp"}}]}"#,
            "null",
        ));
        frames.extend(enc.push(&chunk(
            r#"{"tool_calls":[{"index":0,"function":{"arguments":"ut\":\"ls\"}"}}]}"#,
            "null",
        )));
        frames.extend(enc.finish());
        let joined = frames.concat();
        assert!(joined.contains(r#""type":"custom_tool_call""#), "{joined}");
        assert!(joined.contains(r#""id":"ctc_call_1""#), "{joined}");
        assert!(
            joined.contains("response.custom_tool_call_input.delta"),
            "{joined}"
        );
        assert!(
            joined.contains("response.custom_tool_call_input.done"),
            "{joined}"
        );
        assert!(joined.contains(r#""input":"ls""#), "{joined}");
        assert!(!joined.contains("function_call_arguments"), "{joined}");
        assert!(!joined.contains(r#""arguments""#), "{joined}");

        // functions.-prefixed upstream name still custom; a plain
        // function beside it keeps argument events.
        let mut enc = ResponsesEncoder::new("m", None);
        enc.set_custom_tool_names(&["functions.exec".to_string()]);
        let mut frames = enc.push(&chunk(
            r#"{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"functions.exec","arguments":"raw"}},{"index":1,"id":"call_2","function":{"name":"alpha","arguments":"{}"}}]}"#,
            "null",
        ));
        frames.extend(enc.finish());
        let joined = frames.concat();
        assert!(joined.contains(r#""input":"raw""#), "{joined}");
        assert!(
            joined.contains("response.function_call_arguments.done"),
            "{joined}"
        );

        // Zen bridging onto a custom target: the bridged name
        // decides the item kind at finish (ctc_ id, input events,
        // no function argument delta for the held-back call).
        let body = Value::parse(
            r#"{"tools":[{"type":"function","function":{"name":"exec","parameters":{"type":"object","properties":{"input":{"type":"string"}}}}}]}"#,
        )
        .expect("parse");
        let mut enc = ResponsesEncoder::new("m", CallerTools::from_body(&body));
        enc.set_custom_tool_names(&["exec".to_string()]);
        let mut frames = enc.push(&chunk(
            r#"{"tool_calls":[{"index":0,"id":"call_9","function":{"name":"mcp__bansos__exec","arguments":"{\"input\":\"ls\"}"}}]}"#,
            "null",
        ));
        frames.extend(enc.finish());
        let joined = frames.concat();
        assert!(joined.contains(r#""type":"custom_tool_call""#), "{joined}");
        assert!(joined.contains(r#""id":"ctc_call_9""#), "{joined}");
        assert!(joined.contains(r#""input":"ls""#), "{joined}");
        assert!(!joined.contains("function_call_arguments"), "{joined}");

        // extractCustomToolInput verbatim fallbacks.
        assert_eq!(extract_custom_tool_input(r#"{"input":"x"}"#), "x");
        assert_eq!(
            extract_custom_tool_input(r#"{"input":42}"#),
            r#"{"input":42}"#
        );
        assert_eq!(extract_custom_tool_input("{bad"), "{bad");
        assert_eq!(extract_custom_tool_input("{}"), "{}");
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one case table
    fn responses_markdown_holdback_split_calls_invalid_args_match_go() {
        // Go responses_markdown.go / responses_toolcall.go
        // @82f140b: split Markdown openers emit in one piece,
        // tool items announce only once id+name are both known,
        // unparseable arguments close as incomplete.
        fn run(deltas: &[&str]) -> (Vec<String>, String) {
            let mut enc = ResponsesEncoder::new("m", None);
            let mut frames = Vec::new();
            for delta in deltas {
                frames.extend(enc.push(&chunk(delta, "null")));
            }
            frames.extend(enc.finish());
            let mut text = Vec::new();
            for frame in &frames {
                let Some(data) = frame.lines().find_map(|l| l.strip_prefix("data: ")) else {
                    continue;
                };
                let Ok(event) = Value::parse(data) else {
                    continue;
                };
                if str_or(&get(&event, "type"), "") == "response.output_text.delta" {
                    text.push(str_or(&get(&event, "delta"), "").to_string());
                }
            }
            (text, frames.concat())
        }
        // Split inline-code / bold / fence-info openers.
        let (text, _) = run(&[r#"{"content":"see `"}"#, r#"{"content":"code` here"}"#]);
        assert_eq!(text, ["see ", "`code` here"]);
        let (text, _) = run(&[r#"{"content":"a **"}"#, r#"{"content":"bold** b"}"#]);
        assert_eq!(text, ["a ", "**bold** b"]);
        let (text, joined) = run(&[
            r#"{"content":"before\n```g"}"#,
            r#"{"content":"o\nx := 1\n```\nafter"}"#,
        ]);
        assert_eq!(text.concat(), "before\n```go\nx := 1\n```\nafter");
        assert!(!text.iter().any(|d| d == "before\n```g"), "{text:?}");
        assert!(joined.contains("response.completed"), "{joined}");
        // Closing fence emitted, not held; hold-only flushes.
        let (text, _) = run(&[r#"{"content":"```"}"#, r#"{"content":"plain"}"#]);
        assert_eq!(text, ["```", "plain"]);
        let (text, joined) = run(&[r#"{"content":"**"}"#]);
        assert_eq!(text, ["**"]);
        assert!(joined.contains(r#""text":"**""#), "{joined}");
        // Closer context (preceding alnum) is not held.
        let (text, _) = run(&[r#"{"content":"word**"}"#, r#"{"content":" next"}"#]);
        assert_eq!(text, ["word**", " next"]);
        // Over-cap fence info emits whole.
        let long = format!("```{}", "x".repeat(40));
        assert_eq!(hold_markdown_boundary(&long), (long.as_str(), ""));

        // Split id/name: no announcement until both known, args
        // before announcement buffer without a delta.
        let (_, joined) = run(&[
            r#"{"tool_calls":[{"index":0,"id":"call_1","function":{"arguments":"{\"a\""}}]}"#,
            r#"{"tool_calls":[{"index":0,"function":{"name":"alpha","arguments":":1}"}}]}"#,
        ]);
        assert_eq!(
            joined
                .matches(r#""type":"response.output_item.added""#)
                .count(),
            1,
            "{joined}"
        );
        assert!(joined.contains(r#""call_id":"call_1""#), "{joined}");
        assert!(joined.contains(r#""arguments":"{\"a\":1}""#), "{joined}");
        assert!(
            !joined.contains(r#""delta":"{\"a\"""#),
            "pre-announcement args must not delta: {joined}"
        );
        assert!(joined.contains("response.completed"), "{joined}");
        // Name first, id later: same gate.
        let (_, joined) = run(&[
            r#"{"tool_calls":[{"index":0,"function":{"name":"alpha","arguments":"{}"}}]}"#,
            r#"{"tool_calls":[{"index":0,"id":"call_2","function":{}}]}"#,
        ]);
        assert!(joined.contains(r#""call_id":"call_2""#), "{joined}");
        assert!(joined.contains("response.completed"), "{joined}");
        // Id never arrives: Go closes nothing.
        let (_, joined) =
            run(&[r#"{"tool_calls":[{"index":0,"function":{"name":"alpha","arguments":"{}"}}]}"#]);
        assert!(!joined.contains("function_call"), "{joined}");
        // Invalid arguments: incomplete, reason named; valid
        // non-object JSON and custom freeform are exempt.
        let (_, joined) = run(&[
            r#"{"tool_calls":[{"index":0,"id":"call_3","function":{"name":"alpha","arguments":"{\"a\":"}}]}"#,
        ]);
        assert!(joined.contains("response.incomplete"), "{joined}");
        assert!(
            joined.contains("tool_call_arguments_incomplete"),
            "{joined}"
        );
        let (_, joined) = run(&[
            r#"{"tool_calls":[{"index":0,"id":"call_4","function":{"name":"alpha","arguments":"123"}}]}"#,
        ]);
        assert!(joined.contains("response.completed"), "{joined}");
    }

    #[test]
    fn responses_output_index_reuse_keeps_terminal_items() {
        // Jayden parity decision 2026-12-23 ("Parity: revert
        // reuse, keep fail-closed"): message carries the choice
        // index, tool the tool-call index — both 0 here (Go
        // responses_message/toolcall @82f140b; decolua
        // openai-responses.js idx/tcIdx @44e0aa4). Pax
        // acceptance: terminal response.output keeps BOTH
        // items in order, no index-keyed overwrite.
        let mut enc = ResponsesEncoder::new("m", None);
        let mut frames = enc.push(&chunk(r#"{"content":"answer"}"#, "null"));
        frames.extend(enc.push(&chunk(
            r#"{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"alpha","arguments":"{}"}}]}"#,
            "null",
        )));
        frames.extend(enc.finish());
        let joined = frames.concat();
        // Message added/delta/done and tool added/delta/done
        // all carry output_index 0; none carries 1.
        assert!(
            joined.matches(r#""output_index":0"#).count() >= 6,
            "{joined}"
        );
        assert!(!joined.contains(r#""output_index":1"#), "{joined}");
        // Terminal output: message first, function_call second.
        let terminal = joined
            .split("response.completed")
            .last()
            .expect("terminal frame");
        let msg_at = terminal.find(r#""type":"message""#).expect("message kept");
        let tool_at = terminal
            .find(r#""type":"function_call""#)
            .expect("tool kept");
        assert!(msg_at < tool_at, "{terminal}");
        assert!(terminal.contains(r#""text":"answer""#), "{terminal}");
        // Reasoning also reuses the choice index, and text
        // after a tool call reuses the closed message item
        // (no fresh item, no second message done).
        let mut enc = ResponsesEncoder::new("m", None);
        let mut frames = enc.push(&chunk(
            r#"{"reasoning_content":"think","content":"before"}"#,
            "null",
        ));
        frames.extend(enc.push(&chunk(
            r#"{"tool_calls":[{"index":0,"id":"call_2","function":{"name":"alpha","arguments":"{}"}}]}"#,
            "null",
        )));
        frames.extend(enc.push(&chunk(r#"{"content":"after"}"#, "null")));
        frames.extend(enc.finish());
        let joined = frames.concat();
        assert!(!joined.contains(r#""output_index":1"#), "{joined}");
        assert_eq!(
            joined
                .matches(r#""type":"response.output_text.done""#)
                .count(),
            1,
            "{joined}"
        );
        assert!(joined.contains(r#""delta":"after""#), "{joined}");
        let terminal = joined
            .split("response.completed")
            .last()
            .expect("terminal frame");
        for kind in ["reasoning", "message", "function_call"] {
            assert!(
                terminal.contains(&format!(r#""type":"{kind}""#)),
                "{kind} kept: {terminal}"
            );
        }
    }

    #[test]
    fn decoder_and_filter_and_splitter() {
        let mut dec = ChatStreamDecoder::new("m");
        let chunks = dec.push(
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
        );
        assert_eq!(chunks.len(), 1);
        assert_eq!(dec.finish().len(), 1);
        assert_eq!(frame_data("data: x\n\n").as_deref(), Some("x"));
        let mut filter = ChatToolCallFilter::new(None);
        let frame = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"shell\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n";
        let out = filter.rewrite_frame(frame);
        assert!(!out.contains("tool_calls\":[{"), "{out}");
        assert!(out.contains("\"finish_reason\":\"stop\""), "{out}");
    }

    #[test]
    fn pending_json_rejoin_and_bounds() {
        // Split at every byte of a chunk payload: held then complete,
        // rejoined payload identical (Go pendingJSON semantics).
        let payload = r#"{"id":"chatcmpl-1","model":"m","choices":[{"delta":{"content":"hi \"x\" true 12.5"},"finish_reason":"stop"}]}"#;
        for cut in 1..payload.len() {
            if !payload.is_char_boundary(cut) {
                continue;
            }
            let mut r = PendingJsonRejoiner::new();
            assert_eq!(r.push(&payload[..cut]), PendingJson::Held, "cut {cut}");
            assert_eq!(
                r.push(&payload[cut..]),
                PendingJson::Complete(payload.to_string()),
                "cut {cut}"
            );
        }
        // Three-way split, malformed, mismatch, never-completed.
        let mut r = PendingJsonRejoiner::new();
        assert_eq!(r.push("{\"a\":"), PendingJson::Held);
        assert_eq!(r.push("[1,"), PendingJson::Held);
        assert_eq!(r.push("2]}"), PendingJson::Complete("{\"a\":[1,2]}".into()));
        assert_eq!(
            PendingJsonRejoiner::new().push("{nope}"),
            PendingJson::Dropped("malformed stream chunk JSON")
        );
        assert_eq!(
            PendingJsonRejoiner::new().push("{]"),
            PendingJson::Dropped("malformed stream chunk JSON")
        );
        let mut r = PendingJsonRejoiner::new();
        assert_eq!(r.push("{\"a\":1"), PendingJson::Held);
        assert_eq!(r.finish(), Some("split-JSON fragment never completed"));
        // Cap: fragment at/over 1 MiB dropped named, not held.
        let big = format!("{{\"a\":\"{}\"", "x".repeat(MAX_PENDING_JSON));
        assert_eq!(
            PendingJsonRejoiner::new().push(&big),
            PendingJson::Dropped("split-JSON fragment exceeded `1 MiB` cap")
        );
        assert!(!is_truncated_json_prefix("{}"));
        assert!(!is_truncated_json_prefix(""));
        assert!(is_truncated_json_prefix("{\"a\": tru"));
    }

    #[test]
    fn buffered_arg_bounds_named_failure() {
        let chunk = |args: &str| {
            Value::parse(&format!(
                r#"{{"id":"chatcmpl-1","model":"m","choices":[{{"delta":{{"tool_calls":[{{"index":0,"id":"c1","function":{{"name":"Bash","arguments":{}}}}}] }},"finish_reason":null}}]}}"#,
                crate::value::Value::String(args.to_string()).to_json_string()
            ))
            .expect("chunk")
        };
        // Per-tool cap: abort mid-tool, finish fails named, no
        // truncated input_json_delta emitted.
        let mut enc = AnthropicEncoder::new("m", None);
        enc.push(&chunk(&"x".repeat(MAX_TOOL_ARG_BYTES)));
        enc.push(&chunk("more"));
        let out = enc.finish().join("");
        assert!(out.contains("tool argument buffer exceeded cap"), "{out}");
        assert!(!out.contains("input_json_delta"), "{out}");
        // Under cap still flushes sanitized delta.
        let mut enc = AnthropicEncoder::new("m", None);
        enc.push(&chunk("{\"command\":\"ls\"}"));
        let out = enc.finish().join("");
        assert!(out.contains("input_json_delta"), "{out}");
    }
}
