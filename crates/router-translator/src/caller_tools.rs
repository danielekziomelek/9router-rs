//! Caller-declared tools and the bridges that map injected
//! read/shell/`apply_edit`/mcp-alias calls back onto them: translator
//! sub-unit B (with [`crate::stream`]).
//!
//! Ported from [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
//! `internal/protocols` (`CallerTools`/`CallerToolsFromBody`,
//! `RestoreBridgedCalls`, `McpAlias`/`McpAliasOrigin`, and the
//! shell/read call translation) under rust-anything
//! (`porting/units/translator-stream`).
//!
//! The Go original's `Bridge` returns a translator closure (or nil);
//! here [`CallerTools::has_bridge`] reports whether one exists and
//! [`CallerTools::bridge`] applies it, because the stream encoders
//! distinguish "no bridge" (drop/fallback) from "bridge exists but
//! these arguments do not translate".

use std::collections::HashSet;

use crate::responses::{
    as_str, coalesce, get, has, is_arr, is_num, is_obj, items, js_len, js_slice, js_stringify,
    js_trim, mem, members, num_val, obj, parse_json, str_or, str_val, with,
};
use crate::value::Value;

pub(crate) const SHELL_TOOL_NAMES: [&str; 10] = [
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
];
pub(crate) const READ_TOOL_NAMES: [&str; 9] = [
    "read",
    "read_file",
    "readfile",
    "view",
    "view_file",
    "open_file",
    "file_read",
    "read_text_file",
    "cat",
];
pub(crate) const EDIT_ALIAS: &str = "apply_edit";
pub(crate) const COMMAND_KEYS: [&str; 5] =
    ["command", "cmd", "script", "commandLine", "command_line"];
const WORKDIR_KEYS: [&str; 6] = [
    "workdir",
    "cwd",
    "working_directory",
    "workingDirectory",
    "directory",
    "dir",
];
const TIMEOUT_KEYS: [&str; 3] = ["timeout", "timeout_ms", "timeoutMs"];
const BACKGROUND_KEYS: [&str; 2] = ["run_in_background", "background"];
pub(crate) const PATH_KEYS: [&str; 7] = [
    "path",
    "file_path",
    "filePath",
    "file",
    "filename",
    "target_file",
    "absolute_path",
];
const OFFSET_KEYS: [&str; 3] = ["offset", "start_line", "line_start"];
const LIMIT_KEYS: [&str; 3] = ["limit", "max_lines", "line_count"];
const INTENT_KEYS: [&str; 5] = ["i", "intent", "description", "reason", "summary"];

/// A tool call rewritten onto a caller-declared tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranslatedCall {
    pub name: String,
    /// JSON-encoded arguments.
    pub arguments: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Spec {
    pub(crate) name: String,
    pub(crate) parameters: Value,
}

/// The caller's declared tool set plus the bridges onto it. The
/// default value is a valid empty set (every tool counts as
/// injected); [`CallerTools::from_body`] returns `None` instead when
/// nothing is declared, matching the original's nil.
#[derive(Clone, Debug, Default)]
pub struct CallerTools {
    specs: Vec<Spec>,
    names: HashSet<String>,
    shell_target: Option<Spec>,
    read_target: Option<Spec>,
    edit_target: Option<Spec>,
}

pub(crate) fn tool_specs(body: &Value) -> Vec<Spec> {
    let tools = get(body, "tools");
    if !is_arr(&tools) {
        return Vec::new();
    }
    let mut specs = Vec::new();
    for t in items(&tools) {
        let name = coalesce(get(&get(&t, "function"), "name"), get(&t, "name"));
        let params = coalesce(
            coalesce(
                get(&get(&t, "function"), "parameters"),
                get(&t, "parameters"),
            ),
            coalesce(get(&t, "input_schema"), obj(Vec::new())),
        );
        if let Some(s) = as_str(&name) {
            specs.push(Spec {
                name: s.to_string(),
                parameters: params,
            });
        }
    }
    specs
}

pub(crate) fn pick(schema: &Value, keys: &[&str]) -> Option<String> {
    let props = coalesce(get(schema, "properties"), obj(Vec::new()));
    keys.iter()
        .find(|k| has(&props, k))
        .map(|k| (*k).to_string())
}

fn find_tool(specs: &[Spec], names: &[&str], keys: &[&str]) -> Option<Spec> {
    for n in names {
        for s in specs {
            if s.name.to_lowercase() == *n && pick(&s.parameters, keys).is_some() {
                return Some(s.clone());
            }
        }
    }
    None
}

pub(crate) fn parse_args(raw: &str) -> Option<Value> {
    let raw = if raw.is_empty() { "{}" } else { raw };
    let v = parse_json(raw)?;
    is_obj(&v).then_some(v)
}

impl CallerTools {
    /// Build from a chat/responses/anthropic body (tools in any of
    /// the three shapes), or `None` if it declares none.
    #[must_use]
    pub fn from_body(body: &Value) -> Option<Self> {
        let specs = tool_specs(body);
        if specs.is_empty() {
            return None;
        }
        let names = specs.iter().map(|s| s.name.clone()).collect();
        let shell_target = find_tool(&specs, &SHELL_TOOL_NAMES, &COMMAND_KEYS);
        let read_target = find_tool(&specs, &READ_TOOL_NAMES, &PATH_KEYS);
        let edit_target = specs
            .iter()
            .find(|s| js_trim(&s.name).to_lowercase() == "edit")
            .cloned();
        Some(Self {
            specs,
            names,
            shell_target,
            read_target,
            edit_target,
        })
    }

    /// Whether `name` is a caller-declared tool.
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    /// Whether the caller declared any tools at all.
    #[must_use]
    pub fn any(&self) -> bool {
        !self.specs.is_empty()
    }

    /// Declared tool names in declaration order.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.specs.iter().map(|s| s.name.clone()).collect()
    }

    fn find_spec(&self, name: &str) -> Option<&Spec> {
        self.specs.iter().find(|s| s.name == name)
    }

    /// Whether a bridge exists for an injected tool name (shell,
    /// read, `apply_edit`, or an `mcp__bansos__` alias of a declared
    /// tool). Declared names never bridge.
    #[must_use]
    pub fn has_bridge(&self, name: &str) -> bool {
        if self.names.contains(name) {
            return false;
        }
        if let Some(origin) = mcp_alias_origin(name) {
            return self.find_spec(&origin).is_some();
        }
        if name == EDIT_ALIAS {
            return self.edit_target.is_some();
        }
        if name == "shell" {
            return self.shell_target.is_some();
        }
        if name == "read" {
            return self.read_target.is_some() || self.shell_target.is_some();
        }
        false
    }

    /// Rewrite raw JSON arguments for an injected tool name onto a
    /// caller tool; `None` when there is no bridge or the arguments
    /// do not translate. `call_id` is accepted for parity with the
    /// original's translator shape; no bridge uses it.
    #[must_use]
    pub fn bridge(&self, name: &str, raw: &str, _call_id: &str) -> Option<TranslatedCall> {
        if self.names.contains(name) {
            return None;
        }
        if let Some(origin) = mcp_alias_origin(name) {
            let target = self.find_spec(&origin)?;
            let raw = if raw.is_empty() { "{}" } else { raw };
            return Some(TranslatedCall {
                name: target.name.clone(),
                arguments: raw.to_string(),
            });
        }
        if name == EDIT_ALIAS
            && let Some(target) = &self.edit_target
        {
            let raw = if raw.is_empty() { "{}" } else { raw };
            return Some(TranslatedCall {
                name: target.name.clone(),
                arguments: raw.to_string(),
            });
        }
        if name == "shell"
            && let Some(target) = &self.shell_target
        {
            let args = parse_args(raw)?;
            return shell_call(target, &args);
        }
        if name == "read" && (self.read_target.is_some() || self.shell_target.is_some()) {
            let args = parse_args(raw)?;
            if let Some(target) = &self.read_target {
                return read_call(target, &args);
            }
            let as_shell = read_as_shell(&args)?;
            return shell_call(self.shell_target.as_ref()?, &as_shell);
        }
        None
    }

    /// Rename a declared read tool's arguments back to the caller's
    /// own path field name (the gate advertises it as `filePath`);
    /// `None` when no rename is needed or possible.
    #[must_use]
    pub fn own_args(&self, name: &str, arguments_json: &str) -> Option<TranslatedCall> {
        let target = self.find_spec(name)?;
        let args = parse_args(arguments_json)?;
        if !is_read_name(name) {
            return None;
        }
        let aligned = align_own_read_args(target, &args)?;
        Some(TranslatedCall {
            name: target.name.clone(),
            arguments: js_stringify(&aligned),
        })
    }

    /// Whether a declared tool needs the [`CallerTools::own_args`]
    /// rename, so a streaming caller buffers it instead of
    /// forwarding.
    #[must_use]
    pub fn rename_own_args(&self, name: &str) -> bool {
        let Some(target) = self.find_spec(name) else {
            return false;
        };
        if !is_read_name(name) {
            return false;
        }
        match pick(&target.parameters, &PATH_KEYS) {
            Some(path_key) => path_key != "filePath" && path_key != "path",
            None => false,
        }
    }
}

fn is_read_name(name: &str) -> bool {
    let lower = js_trim(name).to_lowercase();
    READ_TOOL_NAMES.contains(&lower.as_str())
}

fn fill_intent(schema: &Value, mut out: Value, text: &str) -> Value {
    let required = get(schema, "required");
    if !is_arr(&required) {
        return out;
    }
    let props = coalesce(get(schema, "properties"), obj(Vec::new()));
    for k in INTENT_KEYS {
        let listed = items(&required).iter().any(|r| as_str(r) == Some(k));
        if listed && !has(&out, k) && str_or(&get(&get(&props, k), "type"), "") == "string" {
            out = with(&out, k, str_val(text));
        }
    }
    out
}

fn required_met(schema: &Value, out: &Value) -> bool {
    let required = get(schema, "required");
    if !is_arr(&required) {
        return true;
    }
    items(&required)
        .iter()
        .all(|r| as_str(r).is_some_and(|k| has(out, k)))
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Map injected-shell arguments `{command, workdir, timeout,
/// background}` onto the caller's own shell tool schema.
fn shell_call(target: &Spec, args: &Value) -> Option<TranslatedCall> {
    let command = as_str(&get(args, "command"))?.to_string();
    let cmd_key = pick(&target.parameters, &COMMAND_KEYS)?;
    if command.is_empty() {
        return None;
    }
    let mut out = obj(Vec::new());
    let props = coalesce(get(&target.parameters, "properties"), obj(Vec::new()));
    if str_or(&get(&get(&props, &cmd_key), "type"), "") == "array" {
        out = with(
            &out,
            &cmd_key,
            Value::Array(vec![str_val("bash"), str_val("-lc"), str_val(&command)]),
        );
    } else {
        out = with(&out, &cmd_key, str_val(&command));
    }
    if let Some(wd) = pick(&target.parameters, &WORKDIR_KEYS)
        && let Some(s) = as_str(&get(args, "workdir"))
    {
        out = with(&out, &wd, str_val(s));
    }
    if let Some(tk) = pick(&target.parameters, &TIMEOUT_KEYS)
        && is_num(&get(args, "timeout"))
        && num_val(&get(args, "timeout")) > 0.0
    {
        out = with(&out, &tk, get(args, "timeout"));
    }
    if let Some(bg) = pick(&target.parameters, &BACKGROUND_KEYS)
        && get(args, "background").as_bool() == Some(true)
    {
        out = with(&out, &bg, Value::Bool(true));
    }
    let intent = if js_len(&command) > 60 {
        format!("{}...", js_slice(&command, 0, 57))
    } else {
        command.clone()
    };
    out = fill_intent(&target.parameters, out, &format!("Run {intent}"));
    if !required_met(&target.parameters, &out) {
        return None;
    }
    Some(TranslatedCall {
        name: target.name.clone(),
        arguments: js_stringify(&out),
    })
}

/// Map injected-read arguments `{path, offset, limit}` onto the
/// caller's own read tool schema.
fn read_call(target: &Spec, args: &Value) -> Option<TranslatedCall> {
    let path_key = pick(&target.parameters, &PATH_KEYS)?;
    let path = as_str(&get(args, "path"))?.to_string();
    if path.is_empty() {
        return None;
    }
    let mut out = obj(vec![mem(&path_key, str_val(&path))]);
    if let Some(ok) = pick(&target.parameters, &OFFSET_KEYS)
        && is_num(&get(args, "offset"))
    {
        out = with(&out, &ok, get(args, "offset"));
    }
    if let Some(lk) = pick(&target.parameters, &LIMIT_KEYS)
        && is_num(&get(args, "limit"))
    {
        out = with(&out, &lk, get(args, "limit"));
    }
    out = fill_intent(&target.parameters, out, &format!("Read {path}"));
    if !required_met(&target.parameters, &out) {
        return None;
    }
    Some(TranslatedCall {
        name: target.name.clone(),
        arguments: js_stringify(&out),
    })
}

fn read_as_shell(args: &Value) -> Option<Value> {
    let path = as_str(&get(args, "path"))?.to_string();
    if path.is_empty() {
        return None;
    }
    let mut offset: i64 = 1;
    if is_num(&get(args, "offset")) && num_val(&get(args, "offset")) > 0.0 {
        offset = crate::responses::go_int64(num_val(&get(args, "offset")).floor());
    }
    let mut limit: i64 = 2000;
    if is_num(&get(args, "limit")) && num_val(&get(args, "limit")) > 0.0 {
        limit = crate::responses::go_int64(num_val(&get(args, "limit")).floor());
    }
    // Go int64 arithmetic wraps on overflow (offset+limit-1).
    let end = offset.wrapping_add(limit).wrapping_sub(1);
    let cmd = format!("sed -n '{offset},{end}p' -- {}", shell_quote(&path));
    Some(obj(vec![mem("command", str_val(&cmd))]))
}

fn align_own_read_args(target: &Spec, args: &Value) -> Option<Value> {
    let path_key = pick(&target.parameters, &PATH_KEYS)?;
    if path_key == "filePath" || path_key == "path" {
        return None;
    }
    let value = coalesce(get(args, "filePath"), get(args, "path"));
    let s = as_str(&value)?.to_string();
    let out = with(args, &path_key, str_val(&s));
    let kept: Vec<(String, Value)> = members(&out)
        .into_iter()
        .filter(|(k, _)| k != "filePath" && k != "path")
        .collect();
    Some(obj(kept))
}

fn shell_args_from_caller(target: &Spec, args: &Value) -> Option<Value> {
    let cmd_key = pick(&target.parameters, &COMMAND_KEYS)?;
    let raw = get(args, &cmd_key);
    let command = if is_arr(&raw) {
        items(&raw).last().cloned().unwrap_or(Value::Undefined)
    } else {
        raw
    };
    let cmd_str = as_str(&command)?;
    if cmd_str.is_empty() {
        return None;
    }
    let mut out = obj(vec![mem("command", str_val(cmd_str))]);
    if let Some(wd) = pick(&target.parameters, &WORKDIR_KEYS)
        && let Some(s) = as_str(&get(args, &wd))
    {
        out = with(&out, "workdir", str_val(s));
    }
    if let Some(tk) = pick(&target.parameters, &TIMEOUT_KEYS)
        && is_num(&get(args, &tk))
    {
        out = with(&out, "timeout", get(args, &tk));
    }
    if let Some(bg) = pick(&target.parameters, &BACKGROUND_KEYS)
        && get(args, &bg).as_bool() == Some(true)
    {
        out = with(&out, "background", Value::Bool(true));
    }
    Some(out)
}

fn read_args_from_caller(target: &Spec, args: &Value) -> Option<Value> {
    let path_key = pick(&target.parameters, &PATH_KEYS)?;
    let p = as_str(&get(args, &path_key))?.to_string();
    let mut out = obj(vec![mem("path", str_val(&p))]);
    if let Some(ok) = pick(&target.parameters, &OFFSET_KEYS)
        && is_num(&get(args, &ok))
    {
        out = with(&out, "offset", get(args, &ok));
    }
    if let Some(lk) = pick(&target.parameters, &LIMIT_KEYS)
        && is_num(&get(args, &lk))
    {
        out = with(&out, "limit", get(args, &lk));
    }
    Some(out)
}

/// Rewrite history tool calls made under the caller's own
/// shell/read/edit names back to the injected names
/// (`shell`/`read`/`apply_edit`) the gate expects, when the caller
/// did not declare those names itself.
#[must_use]
pub fn restore_bridged_calls(messages: &Value, body: &Value) -> Value {
    if !is_arr(messages) || items(messages).is_empty() {
        return messages.clone();
    }
    let specs = tool_specs(body);
    if specs.is_empty() {
        return messages.clone();
    }
    let declared: HashSet<String> = specs
        .iter()
        .map(|s| js_trim(&s.name).to_lowercase())
        .collect();
    let shell_target = if declared.contains("shell") {
        None
    } else {
        find_tool(&specs, &SHELL_TOOL_NAMES, &COMMAND_KEYS)
    };
    let read_target = if declared.contains("read") {
        None
    } else {
        find_tool(&specs, &READ_TOOL_NAMES, &PATH_KEYS)
    };
    let mut edit_target: Option<Spec> = None;
    if !declared.contains("apply_edit") {
        for s in &specs {
            if js_trim(&s.name).to_lowercase() == "edit"
                && pick(&s.parameters, &["filePath"]).is_none()
            {
                edit_target = Some(s.clone());
                break;
            }
        }
    }
    if shell_target.is_none() && read_target.is_none() && edit_target.is_none() {
        return messages.clone();
    }
    let rewrite = |tc: &Value| -> Value {
        let name = str_or(&get(&get(tc, "function"), "name"), "").to_string();
        let raw = str_or(&get(&get(tc, "function"), "arguments"), "").to_string();
        if name.is_empty() {
            return tc.clone();
        }
        // Lazy: only shell/read targets need parsed args.
        let mut parsed: Option<Option<Value>> = None;
        let parse = |parsed: &mut Option<Option<Value>>| -> Option<Value> {
            if parsed.is_none() {
                *parsed = Some(parse_args(&raw));
            }
            parsed.clone().flatten()
        };
        let replace = |new_name: &str, new_args: Option<&str>| -> Value {
            let mut function = with(&get(tc, "function"), "name", str_val(new_name));
            if let Some(new_args) = new_args {
                function = with(&function, "arguments", str_val(new_args));
            }
            with(tc, "function", function)
        };
        if let Some(target) = &shell_target
            && name == target.name
            && let Some(args) = parse(&mut parsed)
            && let Some(translated) = shell_args_from_caller(target, &args)
        {
            return replace("shell", Some(&js_stringify(&translated)));
        }
        if let Some(target) = &read_target
            && name == target.name
            && let Some(args) = parse(&mut parsed)
            && let Some(translated) = read_args_from_caller(target, &args)
        {
            return replace("read", Some(&js_stringify(&translated)));
        }
        if let Some(target) = &edit_target
            && name == target.name
        {
            return replace("apply_edit", None);
        }
        tc.clone()
    };
    let mut changed = false;
    let mut out: Vec<Value> = Vec::new();
    for m in items(messages) {
        if str_or(&get(&m, "role"), "") != "assistant" || !is_arr(&get(&m, "tool_calls")) {
            out.push(m);
            continue;
        }
        let orig = items(&get(&m, "tool_calls"));
        let tool_calls: Vec<Value> = orig.iter().map(&rewrite).collect();
        if tool_calls == orig {
            out.push(m);
            continue;
        }
        changed = true;
        out.push(with(&m, "tool_calls", Value::Array(tool_calls)));
    }
    if !changed {
        return messages.clone();
    }
    Value::Array(out)
}

const MCP_ALIAS_PREFIX: &str = "mcp__bansos__";

/// Gate-safe alias for a caller tool name: `mcp__bansos__` plus the
/// name with every non-`[A-Za-z0-9-]` character escaped `_x<hex>_`.
#[must_use]
pub fn mcp_alias(name: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::from(MCP_ALIAS_PREFIX);
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            out.push(ch);
        } else {
            let _ = write!(out, "_x{:x}_", ch as u32);
        }
    }
    out
}

/// Inverse of [`mcp_alias`]; `None` when `alias` carries no prefix.
/// A `_x<hex>_` escape whose code point is out of range (or a
/// surrogate, which Go renders as U+FFFD) follows the original.
#[must_use]
pub fn mcp_alias_origin(alias: &str) -> Option<String> {
    let rest = alias.strip_prefix(MCP_ALIAS_PREFIX)?;
    let bytes = rest.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        // Go regexp `_x([0-9a-f]+)_`, leftmost match.
        if bytes[i] == b'_'
            && bytes.get(i + 1) == Some(&b'x')
            && let Some(end) = scan_hex_escape(bytes, i + 2)
        {
            let hex = &rest[i + 2..end];
            match i64::from_str_radix(hex, 16) {
                Ok(code) if code <= 0x10_ffff => {
                    // Go string(rune(code)): surrogates become U+FFFD.
                    let c = u32::try_from(code)
                        .ok()
                        .and_then(char::from_u32)
                        .unwrap_or('\u{fffd}');
                    out.push(c);
                }
                _ => out.push_str(&rest[i..=end]),
            }
            i = end + 1;
            continue;
        }
        // Copy one UTF-8 char.
        let ch_len = utf8_len(bytes[i]);
        let end = (i + ch_len).min(bytes.len());
        out.push_str(&rest[i..end]);
        i = end;
    }
    Some(out)
}

/// End index (the closing `_`) of a `_x<hex>_` escape whose hex run
/// starts at `start`, when the run is non-empty and closed.
fn scan_hex_escape(bytes: &[u8], start: usize) -> Option<usize> {
    let mut j = start;
    while j < bytes.len() && matches!(bytes[j], b'0'..=b'9' | b'a'..=b'f') {
        j += 1;
    }
    if j > start && bytes.get(j) == Some(&b'_') {
        Some(j)
    } else {
        None
    }
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >> 5 == 0b110 {
        2
    } else if first >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_shell_and_alias() {
        let body = Value::parse(
            r#"{"tools":[{"type":"function","function":{"name":"bash","parameters":{"type":"object","properties":{"command":{"type":"string"}}}}}]}"#,
        )
        .expect("parse");
        let tools = CallerTools::from_body(&body).expect("tools");
        assert!(tools.has("bash"));
        assert!(tools.has_bridge("shell"));
        let call = tools
            .bridge("shell", r#"{"command":"ls"}"#, "call_1")
            .expect("bridge");
        assert_eq!(call.name, "bash");
        assert_eq!(call.arguments, r#"{"command":"ls"}"#);
        assert_eq!(mcp_alias("a.b"), "mcp__bansos__a_x2e_b");
        assert_eq!(
            mcp_alias_origin("mcp__bansos__a_x2e_b").as_deref(),
            Some("a.b")
        );
        assert_eq!(mcp_alias_origin("bash"), None);
    }
}
