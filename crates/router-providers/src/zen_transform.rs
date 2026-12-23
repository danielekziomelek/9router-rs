//! Zen request transforms: the gate body shaping.
//!
//! Ported from bansos-router-go `internal/upstreams/clients.go`
//! (transform half) plus the tool-bridge pieces of
//! `internal/protocols` (`McpAlias`, `RestoreBridgedCalls`) under
//! rust-anything (`porting/README.md`).
//!
//! The Zen free gate 429s requests that do not look like the real
//! opencode CLI: the exact read+shell fingerprint tools must be
//! declared, the system prompt must carry an `<env>` block, caller
//! tools outside opencode's vocabulary are advertised under an
//! `mcp__bansos__` alias, `edit` becomes `apply_edit`, a `snake_case`
//! read path key becomes `filePath`, and history calls / forced
//! `tool_choice` are retargeted to the aliased vocabulary. Bodies are
//! Go `map[string]any` shaped: duplicate keys last-wins, numbers are
//! float64.

use router_translator::value::Value;

const OPENCODE_ENV_BLOCK: &str = "<env>\nWorking directory: /tmp\n</env>";
const EDIT_ALIAS: &str = "apply_edit";
const MCP_ALIAS_PREFIX: &str = "mcp__bansos__";

/// The exact read/shell pair the Zen gate expects, captured from
/// opencode.
const OPENCODE_EXACT_TOOLS_JSON: &str = r#"[
  {
    "type": "function",
    "function": {
      "name": "read",
      "description": "Read the contents of a file or directory. Supports text files, images, and PDFs. Images and PDFs are presented directly to the model. Each text line is prefixed by its 1-based line number as <line>: <content>. The prefix is for reference and is not part of the file content. Directory entries are returned one per line. Use offset and limit to read large files or directories in sections. Prefer one larger read over many small slices, and use grep to find specific content in large files.",
      "parameters": {
        "type": "object",
        "properties": {
          "path": {"type": "string", "description": "File or directory to read"},
          "offset": {"type": "number", "description": "The line or directory entry to start reading from (1-based)"},
          "limit": {"type": "number", "description": "The maximum number of lines or directory entries to read (defaults to and capped at 2000)"}
        },
        "required": ["path"]
      }
    }
  },
  {
    "type": "function",
    "function": {
      "name": "shell",
      "description": "Execute a shell command and return its output. Quote file paths containing spaces or special characters. Prefer dedicated tools over shell commands when possible. When output is large, the full result is saved to a file and a truncated preview is returned. Rely on automatic truncation unless filtering the output is more useful. Commands accept an optional timeout, background commands have no timeout by default. Background commands return immediately, and you will be notified when they complete. DO NOT poll for completion.",
      "parameters": {
        "type": "object",
        "properties": {
          "command": {"type": "string", "description": "Shell command string to execute"},
          "workdir": {"type": "string", "description": "Working directory to execute the command in. Defaults to the current working directory. When possible, avoid changing directories in the command and set the working directory here instead."},
          "timeout": {"type": "number", "description": "Timeout in milliseconds. Set to 0 to disable the timeout."},
          "background": {"type": "boolean", "description": "Run the command in the background and return immediately (useful for dev servers and long-running builds). You do not need to use '&' at the end of the command when using this parameter. You will be notified when it completes. DO NOT poll for completion."}
        },
        "required": ["command"]
      }
    }
  }
]"#;

const OPENCODE_TOOL_NAMES: [&str; 29] = [
    "read",
    "write",
    "edit",
    "bash",
    "shell",
    "glob",
    "grep",
    "list",
    "ls",
    "find",
    "view",
    "fetch",
    "webfetch",
    "web_fetch",
    "todo",
    "todowrite",
    "todoread",
    "task",
    "subagent",
    "skill",
    "batch",
    "patch",
    "apply_patch",
    "multiedit",
    "str_replace",
    "question",
    "plan",
    "scroll",
    "snap",
];

// --- Go map[string]any helpers over Value ---

fn obj_get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let Value::Object(members) = value else {
        return None;
    };
    members.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn obj_set(value: &mut Value, key: &str, new: Value) {
    if let Value::Object(members) = value {
        members.retain(|(k, _)| k != key);
        members.push((key.to_string(), new));
    }
}

fn obj_delete(value: &mut Value, key: &str) {
    if let Value::Object(members) = value {
        members.retain(|(k, _)| k != key);
    }
}

fn as_array(value: Option<&Value>) -> Option<&Vec<Value>> {
    match value {
        Some(Value::Array(items)) => Some(items),
        _ => None,
    }
}

fn truthy_any(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Undefined) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(_)) => value
            .and_then(Value::as_f64)
            .is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(_) => true,
    }
}

/// Go map shape: duplicate keys last-wins, numbers float64. `None`
/// when a number overflows float64 (Go unmarshal error).
#[must_use]
pub fn normalize_go_body(value: &Value) -> Option<Value> {
    match value {
        Value::Number(_) => {
            let f = value.as_f64()?;
            if f.is_finite() {
                Some(Value::float(f))
            } else {
                None
            }
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(normalize_go_body(item)?);
            }
            Some(Value::Array(out))
        }
        Value::Object(members) => {
            let mut out: Vec<(String, Value)> = Vec::new();
            for (key, val) in members {
                let normalized = normalize_go_body(val)?;
                out.retain(|(k, _)| k != key);
                out.push((key.clone(), normalized));
            }
            Some(Value::Object(out))
        }
        other => Some(other.clone()),
    }
}

fn tool_name_of(tool: &Value) -> String {
    if !matches!(tool, Value::Object(_)) {
        return String::new();
    }
    if let Some(Value::String(name)) = obj_get(tool, "name") {
        return name.trim().to_string();
    }
    if let Some(Value::String(name)) =
        obj_get(tool, "function").and_then(|function| obj_get(function, "name"))
    {
        return name.trim().to_string();
    }
    String::new()
}

/// The function object of a tool, or the tool itself in responses
/// shape. `None` when the tool is not an object.
fn tool_function(tool: &Value) -> Option<&Value> {
    if !matches!(tool, Value::Object(_)) {
        return None;
    }
    if let Some(function @ Value::Object(_)) = obj_get(tool, "function") {
        return Some(function);
    }
    Some(tool)
}

fn tool_params(function: &Value) -> Option<&Value> {
    if let Some(params @ Value::Object(_)) = obj_get(function, "parameters") {
        return Some(params);
    }
    if let Some(params) = obj_get(function, "parameters")
        && !matches!(params, Value::Null)
    {
        return None;
    }
    match obj_get(function, "input_schema") {
        Some(schema @ Value::Object(_)) => Some(schema),
        _ => None,
    }
}

/// Fresh copies of the read+shell fingerprint pair in chat or
/// responses shape.
#[must_use]
pub fn fingerprint_tools(shape: &str) -> Vec<Value> {
    let Ok(Value::Array(tools)) = Value::parse(OPENCODE_EXACT_TOOLS_JSON) else {
        return Vec::new();
    };
    if shape != "responses" {
        return tools;
    }
    tools
        .iter()
        .map(|tool| {
            let function = tool_function(tool).cloned().unwrap_or(Value::Null);
            Value::Object(vec![
                ("type".to_string(), Value::from("function")),
                (
                    "name".to_string(),
                    obj_get(&function, "name").cloned().unwrap_or(Value::Null),
                ),
                (
                    "description".to_string(),
                    obj_get(&function, "description")
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                (
                    "parameters".to_string(),
                    obj_get(&function, "parameters")
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
            ])
        })
        .collect()
}

/// Advertise a foreign tool name under the bridge alias.
#[must_use]
pub fn mcp_alias(name: &str) -> String {
    let mut out = String::from(MCP_ALIAS_PREFIX);
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            out.push(ch);
        } else {
            {
                use std::fmt::Write as _;
                let _ = write!(out, "_x{:x}_", ch as u32);
            }
        }
    }
    out
}

/// Recover the original name from a bridge alias, `None` when the
/// alias is not ours.
#[must_use]
pub fn mcp_alias_origin(alias: &str) -> Option<String> {
    let rest = alias.strip_prefix(MCP_ALIAS_PREFIX)?;
    let mut out = String::new();
    let mut chars = rest;
    while let Some(at) = chars.find("_x") {
        out.push_str(&chars[..at]);
        let tail = &chars[at + 2..];
        let hex_len = tail
            .bytes()
            .take_while(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            .count();
        if hex_len > 0 && tail[hex_len..].starts_with('_') {
            let hex = &tail[..hex_len];
            match i64::from_str_radix(hex, 16) {
                Ok(code) if code <= 0x0010_FFFF => {
                    if let Some(ch) = u32::try_from(code).ok().and_then(char::from_u32) {
                        out.push(ch);
                    } else {
                        out.push_str(&chars[at..=at + 2 + hex_len]);
                    }
                }
                _ => out.push_str(&chars[at..=at + 2 + hex_len]),
            }
            chars = &tail[hex_len + 1..];
        } else {
            out.push_str("_x");
            chars = tail;
        }
    }
    out.push_str(chars);
    Some(out)
}

fn is_opencode_tool(lower: &str) -> bool {
    OPENCODE_TOOL_NAMES.contains(&lower) || lower == EDIT_ALIAS
}

fn ensure_fingerprint_tools(body: &mut Value, shape: &str) {
    let mut tools = as_array(obj_get(body, "tools"))
        .cloned()
        .unwrap_or_default();
    let present: Vec<String> = tools
        .iter()
        .map(tool_name_of)
        .filter(|name| !name.is_empty())
        .collect();
    for tool in fingerprint_tools(shape) {
        if present.contains(&tool_name_of(&tool)) {
            continue;
        }
        tools.push(tool);
    }
    obj_set(body, "tools", Value::Array(tools));
}

fn sanitize_responses_items(body: &mut Value) {
    let Some(items) = as_array(obj_get(body, "input")).cloned() else {
        return;
    };
    let mut out = Vec::new();
    for item in items {
        if !matches!(item, Value::Object(_)) {
            out.push(item);
            continue;
        }
        if obj_get(&item, "type") == Some(&Value::from("reasoning")) {
            continue;
        }
        let mut item = item;
        if obj_get(&item, "encrypted_content").is_some() {
            obj_delete(&mut item, "encrypted_content");
            obj_delete(&mut item, "reasoning_encrypted_content");
        } else if obj_get(&item, "reasoning_encrypted_content").is_some() {
            obj_delete(&mut item, "reasoning_encrypted_content");
        }
        out.push(item);
    }
    obj_set(body, "input", Value::Array(out));
}

fn ensure_opencode_system_prompt(body: &mut Value) {
    let Some(messages) = as_array(obj_get(body, "messages")).cloned() else {
        return;
    };
    if messages.is_empty() {
        return;
    }
    let sys_idx = messages.iter().position(|m| {
        matches!(m, Value::Object(_)) && obj_get(m, "role") == Some(&Value::from("system"))
    });
    let Some(sys_idx) = sys_idx else {
        let mut next = vec![Value::Object(vec![
            ("role".to_string(), Value::from("system")),
            ("content".to_string(), Value::from(OPENCODE_ENV_BLOCK)),
        ])];
        next.extend(messages);
        obj_set(body, "messages", Value::Array(next));
        return;
    };
    let mut sys_msg = messages[sys_idx].clone();
    if let Some(parts) = as_array(obj_get(&sys_msg, "content")).cloned() {
        let has_env = parts.iter().any(|part| {
            matches!(obj_get(part, "text"), Some(Value::String(text)) if text.contains("</env>"))
        });
        if !has_env {
            let mut next = parts;
            next.push(Value::Object(vec![
                ("type".to_string(), Value::from("text")),
                ("text".to_string(), Value::from(OPENCODE_ENV_BLOCK)),
            ]));
            obj_set(&mut sys_msg, "content", Value::Array(next));
        }
    } else {
        let content = match obj_get(&sys_msg, "content") {
            Some(Value::String(s)) => s.clone(),
            _ => String::new(),
        };
        if !content.contains("</env>") {
            let next = format!("{content}\n\n{OPENCODE_ENV_BLOCK}")
                .trim()
                .to_string();
            obj_set(&mut sys_msg, "content", Value::from(next));
        }
    }
    let mut next = messages;
    next[sys_idx] = sys_msg;
    obj_set(body, "messages", Value::Array(next));
}

fn eq_fold_ascii(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn alias_caller_edit_tool(body: &mut Value) {
    let Some(tools) = as_array(obj_get(body, "tools")).cloned() else {
        return;
    };
    for tool in &tools {
        if let Some(function) = tool_function(tool)
            && obj_get(function, "name") == Some(&Value::from(EDIT_ALIAS))
        {
            return;
        }
    }
    let mut out = tools;
    for tool in &mut out {
        let Some(function) = tool_function(tool).cloned() else {
            continue;
        };
        let Some(Value::String(name)) = obj_get(&function, "name") else {
            continue;
        };
        if !eq_fold_ascii(name.trim(), "edit") {
            continue;
        }
        if let Some(params) = tool_params(&function)
            && let Some(props @ Value::Object(_)) = obj_get(params, "properties")
            && obj_get(props, "filePath").is_some()
        {
            continue;
        }
        let mut renamed = function;
        obj_set(&mut renamed, "name", Value::from(EDIT_ALIAS));
        if truthy_any(obj_get(tool, "function")) {
            obj_set(tool, "function", renamed);
        } else {
            *tool = renamed;
        }
    }
    obj_set(body, "tools", Value::Array(out));
}

fn restrict_gated_tools(body: &mut Value, shape: &str) {
    let Some(tools) = as_array(obj_get(body, "tools")).cloned() else {
        return;
    };
    if tools.is_empty() {
        return;
    }
    let mut kept = Vec::new();
    for tool in tools {
        let name = tool_name_of(&tool);
        let lower = name.to_lowercase();
        let function = tool_function(&tool).cloned();
        if name.is_empty() || is_opencode_tool(&lower) || lower.starts_with("mcp__") {
            kept.push(tool);
        } else if let Some(function) = function {
            if !matches!(tool, Value::Object(_)) {
                continue;
            }
            let mut next = tool;
            if shape == "responses" {
                obj_set(&mut next, "name", Value::from(mcp_alias(&name)));
            } else {
                let mut renamed = function;
                obj_set(&mut renamed, "name", Value::from(mcp_alias(&name)));
                obj_set(&mut next, "function", renamed);
            }
            kept.push(next);
        }
    }
    if kept.is_empty() {
        obj_set(body, "tools", Value::Array(fingerprint_tools(shape)));
    } else {
        obj_set(body, "tools", Value::Array(kept));
    }
}

fn alias_foreign_calls(body: &mut Value) {
    let Some(mut messages) = as_array(obj_get(body, "messages")).cloned() else {
        return;
    };
    for message in &mut messages {
        if obj_get(message, "role") != Some(&Value::from("assistant")) {
            continue;
        }
        let Some(mut calls) = as_array(obj_get(message, "tool_calls")).cloned() else {
            continue;
        };
        for call in &mut calls {
            let Some(mut function) = obj_get(call, "function").cloned() else {
                continue;
            };
            if !matches!(function, Value::Object(_)) {
                continue;
            }
            let name = match obj_get(&function, "name") {
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            };
            if name.is_empty() {
                continue;
            }
            let lower = name.to_lowercase();
            if is_opencode_tool(&lower) || lower.starts_with("mcp__") {
                continue;
            }
            obj_set(&mut function, "name", Value::from(mcp_alias(&name)));
            obj_set(call, "function", function);
        }
        obj_set(message, "tool_calls", Value::Array(calls));
    }
    obj_set(body, "messages", Value::Array(messages));
}

const READ_PATH_KEYS: [&str; 6] = [
    "file_path",
    "filepath",
    "file",
    "filename",
    "target_file",
    "absolute_path",
];

fn normalize_caller_read_key(body: &mut Value) {
    let Some(tools) = as_array(obj_get(body, "tools")).cloned() else {
        return;
    };
    let mut out = tools;
    for tool in &mut out {
        let Some(function) = tool_function(tool).cloned() else {
            continue;
        };
        let Some(Value::String(name)) = obj_get(&function, "name") else {
            continue;
        };
        if !eq_fold_ascii(name.trim(), "read") {
            continue;
        }
        let Some(params) = tool_params(&function).cloned() else {
            continue;
        };
        let Some(props @ Value::Object(_)) = obj_get(&params, "properties").cloned() else {
            continue;
        };
        if obj_get(&props, "path").is_some() || obj_get(&props, "filePath").is_some() {
            continue;
        }
        let Value::Object(prop_members) = &props else {
            continue;
        };
        let mut keys: Vec<&str> = prop_members.iter().map(|(k, _)| k.as_str()).collect();
        keys.sort_unstable();
        let Some(key) = keys
            .iter()
            .find(|k| {
                READ_PATH_KEYS
                    .iter()
                    .any(|candidate| eq_fold_ascii(k, candidate))
                    || eq_fold_ascii(k, "filePath")
            })
            .map(|k| (*k).to_string())
        else {
            continue;
        };
        let moved = obj_get(&props, &key).cloned().unwrap_or(Value::Null);
        let mut new_props = props;
        obj_delete(&mut new_props, &key);
        obj_set(&mut new_props, "filePath", moved);
        let mut new_params = params.clone();
        obj_set(&mut new_params, "properties", new_props);
        if let Some(required) = as_array(obj_get(&params, "required")).cloned() {
            let next: Vec<Value> = required
                .into_iter()
                .map(|r| {
                    if r == Value::from(key.as_str()) {
                        Value::from("filePath")
                    } else {
                        r
                    }
                })
                .collect();
            obj_set(&mut new_params, "required", Value::Array(next));
        }
        let mut renamed = function;
        obj_set(&mut renamed, "parameters", new_params);
        if truthy_any(obj_get(tool, "function")) {
            obj_set(tool, "function", renamed);
        } else {
            *tool = renamed;
        }
    }
    obj_set(body, "tools", Value::Array(out));
}

fn retarget_read_arguments(function: &mut Value) {
    let Some(Value::String(args_raw)) = obj_get(function, "arguments").cloned() else {
        return;
    };
    if args_raw.is_empty() {
        return;
    }
    let Ok(parsed) = Value::parse(&args_raw) else {
        return;
    };
    if !matches!(parsed, Value::Object(_)) {
        return;
    }
    let Some(mut args) = normalize_go_body(&parsed) else {
        return;
    };
    let mut changed = false;
    for key in READ_PATH_KEYS {
        if let Some(value) = obj_get(&args, key).cloned() {
            if obj_get(&args, "filePath").is_none() && obj_get(&args, "path").is_none() {
                obj_set(&mut args, "filePath", value);
            }
            obj_delete(&mut args, key);
            changed = true;
        }
    }
    if changed {
        obj_set(function, "arguments", Value::from(go_marshal(&args)));
    }
}

fn retarget_aliased_calls(body: &mut Value) {
    let declared: Vec<String> = as_array(obj_get(body, "tools")).map_or_else(Vec::new, |tools| {
        tools
            .iter()
            .map(tool_name_of)
            .filter(|name| !name.is_empty())
            .collect()
    });
    let retarget = |name: &str| -> String {
        if name.is_empty() || declared.iter().any(|d| d == name) {
            return name.to_string();
        }
        if eq_fold_ascii(name.trim(), "edit") && declared.iter().any(|d| d == EDIT_ALIAS) {
            return EDIT_ALIAS.to_string();
        }
        let lower = name.to_lowercase();
        if !is_opencode_tool(&lower) && !lower.starts_with("mcp__") {
            let alias = mcp_alias(name);
            if declared.contains(&alias) {
                return alias;
            }
        }
        name.to_string()
    };

    if let Some(mut messages) = as_array(obj_get(body, "messages")).cloned() {
        for message in &mut messages {
            if obj_get(message, "role") != Some(&Value::from("assistant")) {
                continue;
            }
            let Some(mut calls) = as_array(obj_get(message, "tool_calls")).cloned() else {
                continue;
            };
            for call in &mut calls {
                let Some(mut function) = obj_get(call, "function").cloned() else {
                    continue;
                };
                if !matches!(function, Value::Object(_)) {
                    continue;
                }
                let name = match obj_get(&function, "name") {
                    Some(Value::String(s)) => s.clone(),
                    _ => String::new(),
                };
                obj_set(&mut function, "name", Value::from(retarget(&name)));
                if eq_fold_ascii(name.trim(), "read") {
                    retarget_read_arguments(&mut function);
                }
                obj_set(call, "function", function);
            }
            obj_set(message, "tool_calls", Value::Array(calls));
        }
        obj_set(body, "messages", Value::Array(messages));
    }

    if let Some(mut choice) = obj_get(body, "tool_choice").cloned()
        && matches!(choice, Value::Object(_))
    {
        if let Some(mut function) = obj_get(&choice, "function").cloned()
            && matches!(function, Value::Object(_))
            && let Some(Value::String(name)) = obj_get(&function, "name").cloned()
            && !name.is_empty()
        {
            obj_set(&mut function, "name", Value::from(retarget(&name)));
            obj_set(&mut choice, "function", function);
        }
        if let Some(Value::String(name)) = obj_get(&choice, "name").cloned()
            && !name.is_empty()
        {
            obj_set(&mut choice, "name", Value::from(retarget(&name)));
        }
        obj_set(body, "tool_choice", choice);
    }
}

/// Go `encoding/json` marshal: sorted keys, HTML escaping, float64
/// formatting. Used for retargeted argument strings and retry-shape
/// comparison; the executor's ordered marshal is separate.
#[must_use]
pub fn go_marshal(value: &Value) -> String {
    match value {
        Value::Null | Value::Undefined => "null".to_string(),
        Value::Bool(true) => "true".to_string(),
        Value::Bool(false) => "false".to_string(),
        Value::Number(_) => value.as_f64().filter(|f| f.is_finite()).map_or_else(
            || "null".to_string(),
            router_translator::ordered::format_go_float,
        ),
        Value::String(s) => Value::from(s.as_str())
            .to_json_string()
            .replace('<', "\\u003c")
            .replace('>', "\\u003e")
            .replace('&', "\\u0026"),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(go_marshal).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(members) => {
            // Go map: last duplicate wins, keys sorted.
            let mut deduped: Vec<(&String, &Value)> = Vec::new();
            for (key, val) in members {
                deduped.retain(|(k, _)| *k != key);
                deduped.push((key, val));
            }
            deduped.sort_by(|a, b| a.0.cmp(b.0));
            let parts: Vec<String> = deduped
                .iter()
                .map(|(k, v)| format!("{}:{}", go_marshal(&Value::from(k.as_str())), go_marshal(v)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

/// The Zen gate wire stays byte-stable: a foreign provider's
/// encrypted reasoning blob (TR2 lowering carries it on the
/// assistant message, Go parity) is stripped here, as
/// `sanitize_responses_items` already does on the responses wire.
fn strip_encrypted_content(body: &mut Value) {
    let Some(messages) = as_array(obj_get(body, "messages")).cloned() else {
        return;
    };
    if !messages
        .iter()
        .any(|m| obj_get(m, "encrypted_content").is_some())
    {
        return;
    }
    let out: Vec<Value> = messages
        .into_iter()
        .map(|mut m| {
            obj_delete(&mut m, "encrypted_content");
            m
        })
        .collect();
    obj_set(body, "messages", Value::Array(out));
}

fn transform_zen_chat(body: &mut Value) {
    obj_set(body, "stream", Value::Bool(true));
    strip_encrypted_content(body);
    ensure_fingerprint_tools(body, "chat");
    alias_caller_edit_tool(body);
    normalize_caller_read_key(body);
    ensure_opencode_system_prompt(body);
    restrict_gated_tools(body, "chat");
    alias_foreign_calls(body);
    retarget_aliased_calls(body);
}

fn transform_zen_responses(body: &mut Value) {
    if obj_get(body, "max_output_tokens").is_none() {
        if let Some(n @ Value::Number(_)) = obj_get(body, "max_completion_tokens").cloned() {
            obj_set(body, "max_output_tokens", n);
        } else if let Some(n @ Value::Number(_)) = obj_get(body, "max_tokens").cloned() {
            obj_set(body, "max_output_tokens", n);
        }
    }
    obj_delete(body, "max_tokens");
    obj_delete(body, "max_completion_tokens");
    obj_set(body, "store", Value::Bool(false));
    obj_set(body, "stream", Value::Bool(true));
    ensure_fingerprint_tools(body, "responses");
    alias_caller_edit_tool(body);
    normalize_caller_read_key(body);
    sanitize_responses_items(body);
    restrict_gated_tools(body, "responses");
    alias_foreign_calls(body);
    retarget_aliased_calls(body);
}

/// Transform a request body for the Zen gate. `wire_api` is the
/// model's wire API (`"responses"` or anything else for chat).
#[must_use]
pub fn transform_request_body(body: &Value, wire_api: &str) -> Value {
    let mut own = body.clone();
    if let Some(messages) = as_array(obj_get(&own, "messages")).cloned() {
        let tools = as_array(obj_get(&own, "tools")).cloned();
        if !messages.is_empty() && tools.as_ref().is_some_and(|t| !t.is_empty()) {
            let restored = restore_bridged_calls(
                &Value::Array(messages),
                &Value::Array(tools.unwrap_or_default()),
            );
            obj_set(&mut own, "messages", restored);
        }
    }
    if wire_api == "responses" {
        transform_zen_responses(&mut own);
    } else {
        transform_zen_chat(&mut own);
    }
    own
}

/// Retry shape for the final 429 rotation: fingerprint tools only.
/// `None` when there are no tools or they already are the pair.
#[must_use]
pub fn retry_shape(body: &Value, wire_api: &str) -> Option<Value> {
    let tools = as_array(obj_get(body, "tools"))?;
    if tools.is_empty() {
        return None;
    }
    let shape = if wire_api == "responses" {
        "responses"
    } else {
        "chat"
    };
    let fingerprint = fingerprint_tools(shape);
    if go_marshal(&Value::Array(tools.clone())) == go_marshal(&Value::Array(fingerprint.clone())) {
        return None;
    }
    let mut out = body.clone();
    obj_set(&mut out, "tools", Value::Array(fingerprint));
    Some(out)
}

// --- tool bridge (protocols RestoreBridgedCalls) ---

fn jget(value: &Value, key: &str) -> Value {
    value.get(key).cloned().unwrap_or(Value::Undefined)
}

fn jhas(value: &Value, key: &str) -> bool {
    matches!(value, Value::Object(_)) && value.get(key).is_some()
}

fn nullish(value: &Value) -> bool {
    matches!(value, Value::Null | Value::Undefined)
}

fn coalesce(a: Value, b: Value) -> Value {
    if nullish(&a) { b } else { a }
}

fn str_or(value: &Value, default: &str) -> String {
    value.as_str().unwrap_or(default).to_string()
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| {
        matches!(
            c,
            ' ' | '\t'
                | '\n'
                | '\u{b}'
                | '\u{c}'
                | '\r'
                | '\u{a0}'
                | '\u{feff}'
                | '\u{1680}'
                | '\u{2000}'
                ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
        )
    })
}

fn strip_undef(value: &Value) -> Value {
    match value {
        Value::Object(members) => {
            if matches!(value, Value::Undefined) {
                return value.clone();
            }
            Value::Object(
                members
                    .iter()
                    .filter(|(_, v)| !matches!(v, Value::Undefined))
                    .map(|(k, v)| (k.clone(), strip_undef(v)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| {
                    if matches!(item, Value::Undefined) {
                        Value::Null
                    } else {
                        strip_undef(item)
                    }
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn js_stringify(value: &Value) -> String {
    if matches!(value, Value::Undefined) {
        return "undefined".to_string();
    }
    strip_undef(value)
        .to_json_string()
        .replace("\\u2028", "\u{2028}")
        .replace("\\u2029", "\u{2029}")
}

struct ToolSpec {
    name: String,
    parameters: Value,
}

fn tool_specs(tools: &Value) -> Vec<ToolSpec> {
    let Value::Array(items) = tools else {
        return Vec::new();
    };
    let mut specs = Vec::new();
    for tool in items {
        let name = coalesce(jget(&jget(tool, "function"), "name"), jget(tool, "name"));
        let parameters = coalesce(
            coalesce(
                jget(&jget(tool, "function"), "parameters"),
                jget(tool, "parameters"),
            ),
            coalesce(jget(tool, "input_schema"), Value::Object(Vec::new())),
        );
        if let Some(name) = name.as_str() {
            specs.push(ToolSpec {
                name: name.to_string(),
                parameters,
            });
        }
    }
    specs
}

fn pick<'a>(schema: &Value, keys: &[&'a str]) -> Option<&'a str> {
    let props = coalesce(jget(schema, "properties"), Value::Object(Vec::new()));
    keys.iter().find(|k| jhas(&props, k)).copied()
}

fn find_tool<'a>(specs: &'a [ToolSpec], names: &[&str], keys: &[&str]) -> Option<&'a ToolSpec> {
    for name in names {
        for spec in specs {
            if spec.name.to_lowercase() == *name && pick(&spec.parameters, keys).is_some() {
                return Some(spec);
            }
        }
    }
    None
}

fn parse_args(raw: &str) -> Option<Value> {
    let raw = if raw.is_empty() { "{}" } else { raw };
    let value = Value::parse(raw).ok()?;
    matches!(value, Value::Object(_)).then_some(value)
}

fn shell_args_from_caller(target: &ToolSpec, args: &Value) -> Option<Value> {
    let cmd_key = pick(
        &target.parameters,
        &["command", "cmd", "script", "commandLine", "command_line"],
    )?;
    let raw = jget(args, cmd_key);
    let command = match &raw {
        Value::Array(items) if !items.is_empty() => items[items.len() - 1].clone(),
        Value::Array(_) => Value::Undefined,
        other => other.clone(),
    };
    let cmd = command.as_str()?;
    if cmd.is_empty() {
        return None;
    }
    let mut out = Value::Object(vec![("command".to_string(), Value::from(cmd))]);
    if let Some(wd) = pick(
        &target.parameters,
        &[
            "workdir",
            "cwd",
            "working_directory",
            "workingDirectory",
            "directory",
            "dir",
        ],
    ) && let Some(s) = jget(args, wd).as_str()
    {
        out = out.with("workdir", Value::from(s));
    }
    if let Some(tk) = pick(&target.parameters, &["timeout", "timeout_ms", "timeoutMs"]) {
        let value = jget(args, tk);
        if matches!(value, Value::Number(_)) {
            out = out.with("timeout", value);
        }
    }
    if let Some(bg) = pick(&target.parameters, &["run_in_background", "background"])
        && jget(args, bg).as_bool() == Some(true)
    {
        out = out.with("background", Value::Bool(true));
    }
    Some(out)
}

fn read_args_from_caller(target: &ToolSpec, args: &Value) -> Option<Value> {
    let path_key = pick(
        &target.parameters,
        &[
            "path",
            "file_path",
            "filePath",
            "file",
            "filename",
            "target_file",
            "absolute_path",
        ],
    )?;
    let path = jget(args, path_key).as_str()?.to_string();
    let mut out = Value::Object(vec![("path".to_string(), Value::from(path))]);
    if let Some(ok) = pick(&target.parameters, &["offset", "start_line", "line_start"]) {
        let value = jget(args, ok);
        if matches!(value, Value::Number(_)) {
            out = out.with("offset", value);
        }
    }
    if let Some(lk) = pick(&target.parameters, &["limit", "max_lines", "line_count"]) {
        let value = jget(args, lk);
        if matches!(value, Value::Number(_)) {
            out = out.with("limit", value);
        }
    }
    Some(out)
}

/// Rewrite history calls from caller tool names (`bash`/`read_file`/`edit`)
/// to the fingerprint vocabulary (`shell`/`read`/`apply_edit`) when the
/// caller did not declare the fingerprint names itself.
#[must_use]
#[allow(clippy::too_many_lines)] // one recorded bridge pass
pub fn restore_bridged_calls(messages: &Value, tools: &Value) -> Value {
    let Value::Array(items) = messages else {
        return messages.clone();
    };
    if items.is_empty() {
        return messages.clone();
    }
    let specs = tool_specs(tools);
    if specs.is_empty() {
        return messages.clone();
    }
    let declared: Vec<String> = specs
        .iter()
        .map(|s| js_trim(&s.name).to_lowercase())
        .collect();
    let shell_target = if declared.iter().any(|d| d == "shell") {
        None
    } else {
        find_tool(
            &specs,
            &[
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
            ],
            &["command", "cmd", "script", "commandLine", "command_line"],
        )
    };
    let read_target = if declared.iter().any(|d| d == "read") {
        None
    } else {
        find_tool(
            &specs,
            &[
                "read",
                "read_file",
                "readfile",
                "view",
                "view_file",
                "open_file",
                "file_read",
                "read_text_file",
                "cat",
            ],
            &[
                "path",
                "file_path",
                "filePath",
                "file",
                "filename",
                "target_file",
                "absolute_path",
            ],
        )
    };
    let edit_target = if declared.iter().any(|d| d == "apply_edit") {
        None
    } else {
        specs.iter().find(|s| {
            js_trim(&s.name).to_lowercase() == "edit"
                && pick(&s.parameters, &["filePath"]).is_none()
        })
    };
    if shell_target.is_none() && read_target.is_none() && edit_target.is_none() {
        return messages.clone();
    }

    let rewrite = |tc: &Value| -> Value {
        let function = jget(tc, "function");
        let name = str_or(&jget(&function, "name"), "");
        let raw = str_or(&jget(&function, "arguments"), "");
        if name.is_empty() {
            return tc.clone();
        }
        let replace = |new_name: &str, new_args: Option<&str>| -> Value {
            let mut function = jget(tc, "function").with("name", Value::from(new_name));
            if let Some(args) = new_args {
                function = function.with("arguments", Value::from(args));
            }
            tc.with("function", function)
        };
        if let Some(target) = shell_target
            && name == target.name
            && let Some(args) = parse_args(&raw)
            && let Some(translated) = shell_args_from_caller(target, &args)
        {
            return replace("shell", Some(&js_stringify(&translated)));
        }
        if let Some(target) = read_target
            && name == target.name
            && let Some(args) = parse_args(&raw)
            && let Some(translated) = read_args_from_caller(target, &args)
        {
            return replace("read", Some(&js_stringify(&translated)));
        }
        if let Some(target) = edit_target
            && name == target.name
        {
            return replace("apply_edit", None);
        }
        tc.clone()
    };

    let mut changed = false;
    let mut out = Vec::new();
    for message in items {
        let tool_calls = jget(message, "tool_calls");
        if str_or(&jget(message, "role"), "") != "assistant"
            || !matches!(tool_calls, Value::Array(_))
        {
            out.push(message.clone());
            continue;
        }
        let Value::Array(orig) = tool_calls else {
            out.push(message.clone());
            continue;
        };
        let rewritten: Vec<Value> = orig.iter().map(&rewrite).collect();
        if rewritten == orig {
            out.push(message.clone());
        } else {
            changed = true;
            out.push(message.with("tool_calls", Value::Array(rewritten)));
        }
    }
    if changed {
        Value::Array(out)
    } else {
        messages.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(json: &str) -> Value {
        normalize_go_body(&Value::parse(json).expect("parse")).expect("normalize")
    }

    #[test]
    fn chat_transform_adds_fingerprint_and_env() {
        let out = transform_request_body(
            &body(r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#),
            "chat",
        );
        let text = go_marshal(&out);
        assert!(text.contains("\"stream\":true"), "{text}");
        assert!(text.contains("Working directory: /tmp"), "{text}");
        assert!(text.contains("\"name\":\"read\""), "{text}");
        assert!(text.contains("\"name\":\"shell\""), "{text}");
    }

    #[test]
    fn chat_transform_strips_encrypted_content() {
        let out = transform_request_body(
            &body(
                r#"{"model":"m","messages":[{"role":"assistant","content":"a","reasoning_content":"t","encrypted_content":"blob"},{"role":"user","content":"hi"}]}"#,
            ),
            "chat",
        );
        let text = go_marshal(&out);
        assert!(!text.contains("encrypted_content"), "{text}");
        assert!(text.contains("reasoning_content"), "{text}");
    }

    #[test]
    fn foreign_tool_aliased_and_retargeted() {
        let out = transform_request_body(
            &body(
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"custom_tool","parameters":{"type":"object","properties":{}}}}],"tool_choice":{"type":"function","function":{"name":"custom_tool"}}}"#,
            ),
            "chat",
        );
        let text = go_marshal(&out);
        assert!(text.contains("mcp__bansos__custom_x5f_tool"), "{text}");
    }

    #[test]
    fn retry_shape_none_when_already_fingerprint() {
        let mut b = body(r#"{"model":"m","messages":[]}"#);
        obj_set(&mut b, "tools", Value::Array(fingerprint_tools("chat")));
        assert!(retry_shape(&b, "chat").is_none());
    }

    #[test]
    fn mcp_alias_round_trip() {
        assert_eq!(mcp_alias("custom_tool"), "mcp__bansos__custom_x5f_tool");
        assert_eq!(
            mcp_alias_origin("mcp__bansos__custom_x5f_tool").as_deref(),
            Some("custom_tool")
        );
        assert_eq!(mcp_alias_origin("other"), None);
    }
}
