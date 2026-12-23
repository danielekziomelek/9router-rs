//! Go `sanitizeToolArgs` (`internal/translator/sanitize.go`
//! @`82f140b`) for the non-streaming Anthropic response lane:
//! repair bad tool arguments from non-Anthropic models before
//! they reach the client. JS `openai-to-claude.js:15` carries
//! only the `Read` branch; Go's wider branch set wins.
//! Streaming-lane sanitizing (buffered tool close) is TR6.
//!
//! Branch tools re-marshal Go-map style: keys sorted
//! recursively, numbers through `float64`, duplicate keys
//! last-wins. Tools with no branch pass bytes untouched, so
//! large integers and unusual number spellings survive.
//! Go map-iteration fallbacks (any-string scans) run in
//! sorted-key order here — deterministic where Go is not.

use crate::responses::{js_trim, parse_json};
use crate::value::Value;

type Members = Vec<(String, Value)>;

fn has(args: &Members, key: &str) -> bool {
    args.iter().any(|(k, _)| k == key)
}

fn get<'a>(args: &'a Members, key: &str) -> Option<&'a Value> {
    args.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn set(args: &mut Members, key: &str, value: Value) {
    if let Some(slot) = args.iter_mut().find(|(k, _)| k == key) {
        slot.1 = value;
    } else {
        args.push((key.to_string(), value));
    }
}

fn delete(args: &mut Members, key: &str) {
    args.retain(|(k, _)| k != key);
}

fn get_str<'a>(args: &'a Members, key: &str) -> Option<&'a str> {
    get(args, key).and_then(Value::as_str)
}

fn sorted_keys(args: &Members) -> Vec<String> {
    let mut keys: Vec<String> = args.iter().map(|(k, _)| k.clone()).collect();
    keys.sort();
    keys
}

/// First non-blank string value in sorted-key order (Go scans
/// the map in iteration order).
fn first_string_value(args: &Members) -> Option<String> {
    for key in sorted_keys(args) {
        if let Some(s) = get_str(args, &key)
            && !js_trim(s).is_empty()
        {
            return Some(s.to_string());
        }
    }
    None
}

/// Go map re-marshal shape: sorted keys recursively, numbers
/// through float64, duplicate keys last-wins.
pub(crate) fn normalize_go_map(value: &Value) -> Value {
    match value {
        Value::Object(members) => {
            let mut out: Members = Vec::new();
            for (k, v) in members {
                set(&mut out, k, normalize_go_map(v));
            }
            out.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(normalize_go_map).collect()),
        Value::Number(_) => value.as_f64().map_or(Value::Null, Value::float),
        other => other.clone(),
    }
}

fn branch(name: &str, lower: &str) -> Option<Branch> {
    if name == "Read" || lower == "view_file" || lower == "read_file" {
        Some(Branch::Read)
    } else if name == "Write" || lower == "write_to_file" || lower == "write_file" {
        Some(Branch::Write)
    } else if name == "Edit" || lower == "replace_file_content" || lower == "edit_file" {
        Some(Branch::Edit)
    } else if lower == "grep" || lower == "glob" {
        Some(Branch::Pattern)
    } else if lower.contains("search") || lower == "websearch" {
        Some(Branch::Search)
    } else if lower.contains("fetch") || lower == "web_fetch" || lower == "read_url" {
        Some(Branch::Fetch)
    } else if lower == "bash" || lower == "run_command" || lower == "terminal" {
        Some(Branch::Bash)
    } else if lower == "monitor" {
        Some(Branch::Monitor)
    } else if lower == "skill" {
        Some(Branch::Skill)
    } else if matches!(lower, "agent" | "agent_ide" | "subagent" | "task") {
        Some(Branch::Agent)
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Branch {
    Read,
    Write,
    Edit,
    Pattern,
    Search,
    Fetch,
    Bash,
    Monitor,
    Skill,
    Agent,
}

/// Go `RepairTruncatedJSON` close-containers step, shared with
/// the response lane's truncated-args repair.
#[must_use]
pub fn repair_truncated_json(s: &str) -> String {
    let mut stack: Vec<char> = Vec::new();
    let mut in_str = false;
    let mut escaped = false;
    for c in s.chars() {
        if in_str {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' | '[' => stack.push(c),
            '}' if stack.last() == Some(&'{') => {
                stack.pop();
            }
            ']' if stack.last() == Some(&'[') => {
                stack.pop();
            }
            _ => {}
        }
    }
    let mut out = s.to_string();
    if in_str {
        if escaped {
            out.push('\\');
        }
        out.push('"');
    }
    while let Some(open) = stack.pop() {
        out.push(if open == '{' { '}' } else { ']' });
    }
    out
}

/// Parse the first complete JSON value in `s`, ignoring any
/// trailing bytes. `None` when the first value is incomplete or
/// not a container/string scalar we can bound.
fn parse_first_value(s: &str) -> Option<Value> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    let end = match bytes[i] {
        b'{' | b'[' => {
            let mut stack: Vec<u8> = Vec::new();
            let mut in_str = false;
            let mut escaped = false;
            let mut j = i;
            loop {
                if j >= bytes.len() {
                    return None;
                }
                let c = bytes[j];
                if in_str {
                    if escaped {
                        escaped = false;
                    } else if c == b'\\' {
                        escaped = true;
                    } else if c == b'"' {
                        in_str = false;
                    }
                } else {
                    match c {
                        b'"' => in_str = true,
                        b'{' | b'[' => stack.push(c),
                        b'}' | b']' => {
                            let open = stack.pop()?;
                            if (open == b'{') != (c == b'}') {
                                return None;
                            }
                            if stack.is_empty() {
                                break j + 1;
                            }
                        }
                        _ => {}
                    }
                }
                j += 1;
            }
        }
        b'"' => {
            let mut escaped = false;
            let mut j = i + 1;
            loop {
                if j >= bytes.len() {
                    return None;
                }
                match bytes[j] {
                    _ if escaped => escaped = false,
                    b'\\' => escaped = true,
                    b'"' => break j + 1,
                    _ => {}
                }
                j += 1;
            }
        }
        _ => return None,
    };
    parse_json(&s[i..end])
}

/// Sanitize one tool call's arguments JSON string. Returns
/// the (possibly unchanged) arguments string.
#[must_use]
pub fn sanitize_tool_args(tool_name: &str, args_json: &str) -> String {
    let mut args_json = args_json.to_string();
    if args_json.is_empty() || args_json == "null" || js_trim(&args_json).is_empty() {
        args_json = "{}".to_string();
    }
    let name = tool_name.strip_prefix("proxy_").unwrap_or(tool_name);
    let lower = name.to_ascii_lowercase();
    let Some(kind) = branch(name, &lower) else {
        return args_json;
    };
    // Go `encoding/json/v2` Unmarshal into a map reads the
    // first JSON value and ignores trailing bytes (concatenated
    // fragments, an extra `}`), so fall back to the first value.
    let mut parsed = parse_json(&args_json).or_else(|| parse_first_value(&args_json));
    if !matches!(parsed, Some(Value::Object(_))) {
        let repaired = repair_truncated_json(&args_json);
        if repaired != args_json
            && let Some(v @ Value::Object(_)) = parse_json(&repaired)
        {
            args_json = repaired;
            parsed = Some(v);
        }
    }
    let mut args: Members = if matches!(parsed, Some(Value::Null)) {
        Vec::new()
    } else if let Some(Value::Object(members)) = parsed {
        if let Value::Object(m) = normalize_go_map(&Value::Object(members)) {
            m
        } else {
            Vec::new()
        }
    } else {
        // JSON-string args unwrap for search/fetch only.
        let is_search_fetch =
            lower.contains("search") || lower.contains("fetch") || lower.contains("read_url");
        match parse_json(&args_json) {
            Some(Value::String(s)) if is_search_fetch && !s.is_empty() => {
                vec![("query".to_string(), Value::String(s))]
            }
            _ => return args_json,
        }
    };
    let orig = args_json.clone();
    match kind {
        Branch::Read => sanitize_read(&mut args),
        Branch::Write => sanitize_write(&mut args),
        Branch::Edit => sanitize_edit(&mut args),
        Branch::Pattern => sanitize_pattern(&mut args),
        Branch::Search => {
            sanitize_search(&mut args);
            search_query_fallback(&mut args, &orig);
        }
        Branch::Fetch => sanitize_fetch(&mut args, &orig),
        Branch::Bash => sanitize_bash(&mut args),
        Branch::Monitor => sanitize_monitor(&mut args),
        Branch::Skill => sanitize_skill(&mut args),
        Branch::Agent => sanitize_agent(&mut args),
    }
    if lower.contains("search")
        && has(&args, "query")
        && get_str(&args, "query").is_none()
        && matches!(get(&args, "query"), Some(Value::Null))
    {
        delete(&mut args, "query");
        delete(&mut args, "q");
        delete(&mut args, "queries");
    }
    normalize_go_map(&Value::Object(args)).to_json_string()
}

fn unwrap_wrappers(args: &mut Members) {
    for wrapper in ["input", "params", "arguments", "parameters"] {
        if let Some(Value::Object(inner)) = get(args, wrapper).cloned() {
            for (k, v) in inner {
                if !has(args, &k) {
                    args.push((k, v));
                }
            }
        }
    }
}

fn sanitize_fetch(args: &mut Members, orig: &str) {
    unwrap_wrappers(args);
    if !has(args, "url") {
        let mut found = None;
        for alt in ["uri", "link", "href", "website", "target_url"] {
            if let Some(u) = get_str(args, alt)
                && !u.is_empty()
            {
                found = Some(u.to_string());
                break;
            }
        }
        if found.is_none() {
            for key in sorted_keys(args) {
                if let Some(s) = get_str(args, &key)
                    && (s.starts_with("http://") || s.starts_with("https://"))
                {
                    found = Some(s.to_string());
                    break;
                }
            }
        }
        if found.is_none() && !orig.is_empty() && orig != "{}" && orig != "null" {
            let trimmed = orig.trim_matches(|c| matches!(c, '"' | ' ' | '\t' | '\n' | '\r'));
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                found = Some(trimmed.to_string());
            }
        }
        if let Some(url) = found {
            set(args, "url", Value::String(url));
        }
    }
    if matches!(get(args, "url"), Some(Value::Null)) {
        delete(args, "url");
    }
}

fn sanitize_search(args: &mut Members) {
    unwrap_wrappers(args);
    if !has(args, "query") {
        let mut found = None;
        for alt in [
            "q",
            "search_query",
            "search_terms",
            "keyword",
            "prompt",
            "text",
        ] {
            if let Some(q) = get_str(args, alt)
                && !q.is_empty()
            {
                found = Some(q.to_string());
                break;
            }
        }
        if found.is_none()
            && let Some(Value::Array(queries)) = get(args, "queries").cloned()
            && let Some(first) = queries.first()
        {
            match first {
                Value::String(s) if !s.is_empty() => found = Some(s.clone()),
                Value::Object(m) => {
                    for alt in ["q", "query"] {
                        if let Some(q) = get_str(m, alt)
                            && !q.is_empty()
                        {
                            found = Some(q.to_string());
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        if found.is_none()
            && let Some(Value::Array(queries)) = get(args, "search_queries").cloned()
            && let Some(Value::String(s)) = queries.first()
            && !s.is_empty()
        {
            found = Some(s.clone());
        }
        if let Some(q) = found {
            set(args, "query", Value::String(q));
        }
    }
    if let Some(Value::Array(items)) = get(args, "query").cloned()
        && let Some(Value::String(first)) = items.first()
    {
        let first = first.clone();
        set(args, "query", Value::String(first));
    }
    if let Some(q) = get_str(args, "query")
        && !q.is_empty()
    {
        let trimmed = js_trim(q).to_string();
        set(args, "query", Value::String(trimmed));
    }
}

/// Go `web_search` query fallback after `sanitizeSearchArgs`:
/// any non-blank string value, then the raw string, then the
/// generic `"search"` — Claude's `web_search` schema requires a
/// string query and allows only that key.
fn search_query_fallback(args: &mut Members, orig: &str) {
    let query_ok = get_str(args, "query").is_some_and(|q| !js_trim(q).is_empty());
    if query_ok {
        return;
    }
    if let Some(s) = first_string_value(args) {
        // Go skips the query value itself in the empty-query
        // scan; a non-blank query already returned above, so
        // the first non-blank value is never the query.
        set(args, "query", Value::String(js_trim(&s).to_string()));
        return;
    }
    if !has(args, "query") && !orig.is_empty() && orig != "{}" && orig != "null" {
        let trimmed = orig.trim_matches(|c| matches!(c, '"' | ' ' | '\t' | '\n' | '\r'));
        if !trimmed.is_empty()
            && trimmed != "{}"
            && trimmed != "null"
            && !trimmed.starts_with('{')
            && !trimmed.starts_with('[')
        {
            set(args, "query", Value::String(trimmed.to_string()));
            return;
        }
    }
    if matches!(get(args, "query"), Some(Value::Null)) {
        delete(args, "query");
    }
    if !has(args, "query") {
        set(args, "query", Value::String("search".to_string()));
    }
}

fn sanitize_file_path(args: &mut Members) {
    if has(args, "file_path") {
        return;
    }
    for alt in ["path", "filePath", "filename", "file"] {
        if let Some(v) = get_str(args, alt)
            && !js_trim(v).is_empty()
        {
            let v = js_trim(v).to_string();
            set(args, "file_path", Value::String(v));
            delete(args, alt);
            break;
        }
    }
}

fn delete_extras(args: &mut Members, extras: &[&str]) {
    for extra in extras {
        delete(args, extra);
    }
}

fn rename_first_string(args: &mut Members, target: &str, alts: &[&str], trim: bool) {
    if has(args, target) {
        return;
    }
    for alt in alts {
        if let Some(v) = get_str(args, alt)
            && (!trim || !js_trim(v).is_empty())
        {
            let v = if trim {
                js_trim(v).to_string()
            } else {
                v.to_string()
            };
            set(args, target, Value::String(v));
            delete(args, alt);
            break;
        }
    }
}

fn sanitize_write(args: &mut Members) {
    sanitize_file_path(args);
    rename_first_string(
        args,
        "content",
        &["contents", "text", "body", "data", "code"],
        false,
    );
    delete_extras(
        args,
        &["description", "title", "comment", "explanation", "thought"],
    );
}

fn sanitize_edit(args: &mut Members) {
    sanitize_file_path(args);
    rename_first_string(
        args,
        "old_string",
        &[
            "old_str",
            "oldStr",
            "old_text",
            "oldText",
            "old",
            "old_content",
            "oldString",
        ],
        false,
    );
    rename_first_string(
        args,
        "new_string",
        &[
            "new_str",
            "newStr",
            "new_text",
            "newText",
            "new",
            "new_content",
            "newString",
        ],
        false,
    );
    if !has(args, "replace_all")
        && let Some(v) = get(args, "replaceAll").and_then(Value::as_bool)
    {
        set(args, "replace_all", Value::Bool(v));
        delete(args, "replaceAll");
    }
    delete_extras(
        args,
        &["description", "title", "comment", "explanation", "thought"],
    );
}

fn sanitize_pattern(args: &mut Members) {
    rename_first_string(
        args,
        "pattern",
        &["query", "regex", "search", "search_pattern"],
        true,
    );
    rename_first_string(args, "path", &["dir", "directory", "folder"], true);
    delete_extras(args, &["thought", "explanation", "n"]);
}

fn sanitize_monitor(args: &mut Members) {
    if get_str(args, "command").is_some_and(|c| !js_trim(c).is_empty()) {
        delete(args, "ws");
    } else if has(args, "ws") && !matches!(get(args, "ws"), Some(Value::Null)) {
        delete(args, "command");
    }
    delete_extras(args, &["thought", "explanation"]);
}

fn sanitize_skill(args: &mut Members) {
    rename_first_string(args, "skill", &["name", "skill_name", "skillName"], true);
    delete_extras(args, &["thought", "explanation"]);
}

fn sanitize_agent(args: &mut Members) {
    rename_first_string(
        args,
        "prompt",
        &["task", "instruction", "content", "message"],
        true,
    );
    let desc_ok = get_str(args, "description").is_some_and(|d| !js_trim(d).is_empty());
    if !desc_ok {
        let mut found = false;
        for alt in ["title", "summary", "task_description", "name", "desc"] {
            if let Some(v) = get_str(args, alt)
                && !js_trim(v).is_empty()
            {
                let v = js_trim(v).to_string();
                set(args, "description", Value::String(v));
                delete(args, alt);
                found = true;
                break;
            }
        }
        if !found {
            if let Some(prompt) = get_str(args, "prompt")
                && !js_trim(prompt).is_empty()
            {
                let words: Vec<&str> = js_trim(prompt).split_whitespace().take(5).collect();
                set(args, "description", Value::String(words.join(" ")));
            } else {
                set(
                    args,
                    "description",
                    Value::String("Run subagent task".to_string()),
                );
            }
        }
    }
    delete_extras(args, &["thought", "explanation"]);
}

fn sanitize_bash(args: &mut Members) {
    if !has(args, "command") {
        for alt in ["cmd", "CommandLine", "script"] {
            if let Some(v) = get_str(args, alt)
                && !v.is_empty()
            {
                let v = v.to_string();
                set(args, "command", Value::String(v));
                break;
            }
        }
    }
    delete_extras(
        args,
        &["cmd", "CommandLine", "script", "thought", "explanation"],
    );
}

/// Go `fmt.Sscanf(v, "%d")`: leading spaces, sign, digit run.
fn scan_int(s: &str) -> Option<i64> {
    let t = s.trim_start();
    let (sign, digits) = match t.strip_prefix('-') {
        Some(rest) => (-1_i64, rest),
        None => (1_i64, t.strip_prefix('+').unwrap_or(t)),
    };
    let run: String = digits.chars().take_while(char::is_ascii_digit).collect();
    if run.is_empty() {
        return None;
    }
    run.parse::<i64>().ok().map(|n| sign * n)
}

fn sanitize_read(args: &mut Members) {
    sanitize_file_path(args);
    delete_extras(args, &["thought", "explanation", "comment"]);
    if has(args, "limit") {
        if let Some(s) = get_str(args, "limit")
            && let Some(n) = scan_int(s)
        {
            set(args, "limit", Value::from(n));
        }
        if let Some(n) = get(args, "limit").and_then(Value::as_f64) {
            #[allow(clippy::cast_possible_truncation)]
            let n = n as i64;
            if n > 2000 {
                set(args, "limit", Value::from(2000_i64));
            } else if n < 1 {
                delete(args, "limit");
            } else {
                set(args, "limit", Value::from(n));
            }
        }
    }
    if has(args, "offset") {
        if let Some(s) = get_str(args, "offset")
            && let Some(n) = scan_int(s)
        {
            set(args, "offset", Value::from(n));
        }
        if let Some(n) = get(args, "offset").and_then(Value::as_f64) {
            #[allow(clippy::cast_possible_truncation)]
            let n = n as i64;
            set(args, "offset", Value::from(n.max(0)));
        }
    }
    if has(args, "pages") {
        let file_path = get_str(args, "file_path").unwrap_or("").to_string();
        let pages = get_str(args, "pages").unwrap_or("").to_string();
        if !is_valid_pdf_pages(&file_path, &pages) {
            delete(args, "pages");
        }
    }
}

fn is_valid_pdf_pages(file_path: &str, pages: &str) -> bool {
    if file_path.is_empty() || pages.is_empty() {
        return false;
    }
    if !file_path.to_ascii_lowercase().ends_with(".pdf") {
        return false;
    }
    // ^\d+(-\d+)?$
    let mut parts = pages.split('-');
    let first = parts.next().unwrap_or("");
    if first.is_empty() || !first.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    match (parts.next(), parts.next()) {
        (None, None) => true,
        (Some(second), None) => !second.is_empty() && second.chars().all(|c| c.is_ascii_digit()),
        _ => false,
    }
}
