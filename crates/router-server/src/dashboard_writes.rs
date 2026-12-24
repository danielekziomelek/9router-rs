//! Dashboard write cores: pure request -> (status, body, new
//! raw config map) functions behind the write handlers in
//! `lib.rs`, porting 9router-go's dashboard write handlers
//! (`settings.go`, `combos.go`, `combos_smart.go`, `models*.go`,
//! `cache.go`, `model_breaker.go`, `consolelog.go`,
//! `playground.go`, `system_restart.go`) onto this router's
//! `config.json` raw map. Recorded with rust-anything against
//! the real Go handlers over a temp DB (counts in
//! `docs/PORTING.md`; evidence stays local, never committed).
//!
//! Mapping decisions where this router differs:
//! - Go's settings row / kv scopes / combo rows all live in the
//!   one raw top-level config map (`disabledModels`,
//!   `modelAliases`, `customModels`, `modelHealth`,
//!   `comboStrategies`, `combos`, plus `comboMeta` for
//!   kind/customPrompt/matchRules/fallbackStatusCodes, which
//!   the stored combo shape has no columns for).
//! - Combo `id` is the combo name (the read view's id), so a
//!   client-supplied create id is honored only as the name
//!   lookup key in the response; creates answer `id: <name>`.
//! - Dashboard auth (1a-iii) is intercepted in `lib.rs`
//!   before this core runs: `newPassword`/`currentPassword`/
//!   `requireLogin`/SSO fields never reach the raw map (the
//!   core strips them defensively), and the password hash
//!   lives only in `auth.sqlite3`. Secret settings are
//!   stored but never echoed (the settings view strips
//!   them).
//! - There is no semantic cache: cache deletes validate like
//!   Go and report the empty-cache counts Go reports when no
//!   cache is configured.

use serde_json::{Map, Value, json};

/// One write outcome: HTTP status, JSON body, and the new raw
/// config map when the write changed it (`None` = no persist).
#[derive(Debug, Clone, PartialEq)]
pub struct WriteOutcome {
    pub status: u16,
    pub body: Value,
    pub raw: Option<Map<String, Value>>,
}

pub(crate) fn ok(body: Value, raw: Map<String, Value>) -> WriteOutcome {
    WriteOutcome {
        status: 200,
        body,
        raw: Some(raw),
    }
}

pub(crate) fn ok_no_write(body: Value) -> WriteOutcome {
    WriteOutcome {
        status: 200,
        body,
        raw: None,
    }
}

/// Go `handlerutil.WriteJSONError` envelope; type/code derive
/// from the status.
pub(crate) fn error(status: u16, message: &str) -> WriteOutcome {
    let (typ, code) = match status {
        400 => ("invalid_request_error", "bad_request"),
        401 => ("authentication_error", "invalid_api_key"),
        404 => ("invalid_request_error", "model_not_found"),
        500 => ("server_error", "internal_server_error"),
        503 => ("server_error", "service_unavailable"),
        _ => ("invalid_request_error", ""),
    };
    let code = if code.is_empty() {
        status.to_string()
    } else {
        code.to_string()
    };
    let _ = typ;
    WriteOutcome {
        status,
        body: json!({
            "error": {
                "message": message,
                "type": match status {
                    401 => "authentication_error",
                    500 | 503 => "server_error",
                    _ => "invalid_request_error",
                },
                "code": code,
            }
        }),
        raw: None,
    }
}

/// Flat `{error, code, details}` body (smart-rule and
/// name-conflict errors in Go).
pub(crate) fn flat_error(status: u16, message: &str, code: &str) -> WriteOutcome {
    WriteOutcome {
        status,
        body: json!({ "error": message, "code": code, "details": message }),
        raw: None,
    }
}

fn parse_body(body: &str) -> Option<Value> {
    serde_json::from_str(body).ok()
}

fn object_body(body: &str) -> Option<Map<String, Value>> {
    match parse_body(body) {
        Some(Value::Object(map)) => Some(map),
        _ => None,
    }
}

fn raw_object<'a>(raw: &'a Map<String, Value>, key: &str) -> Option<&'a Map<String, Value>> {
    raw.get(key).and_then(Value::as_object)
}

fn raw_object_mut<'a>(raw: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    if !matches!(raw.get(key), Some(Value::Object(_))) {
        raw.insert(key.to_string(), Value::Object(Map::new()));
    }
    match raw.get_mut(key) {
        Some(Value::Object(map)) => map,
        _ => unreachable!("just inserted an object"),
    }
}

fn str_field<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

// ---------- settings ----------

const SETTINGS_PROTECTED: [&str; 4] = [
    "password",
    "tokenVersion",
    "mitmSudoEncrypted",
    "ssoLastTestOk",
];

const SETTINGS_NUMERIC: [&str; 22] = [
    "defaultRpm",
    "defaultTpm",
    "defaultConcurrency",
    "rateWindowSeconds",
    "perIpRpm",
    "perIpRph",
    "perIpRpd",
    "perIpConcurrency",
    "retentionDays",
    "maxRequestRecords",
    "usageHistoryRetentionDays",
    "traceTailSampleRate",
    "traceTailSlowMs",
    "rtkMaxLines",
    "rtkMaxChars",
    "headroomTimeoutMs",
    "semanticCacheTTL",
    "semanticCacheMaxEntries",
    "stickyRoundRobinLimit",
    "comboStickyRoundRobinLimit",
    "comboMemberAttemptCap",
    "totalRequestTimeoutMs",
];

const THINKING_MODES: [&str; 10] = [
    "auto", "on", "off", "none", "minimal", "low", "medium", "high", "xhigh", "max",
];

/// Plugin toggle keys the settings view overlays from the
/// stored plugins config; writes map back into raw `plugins`
/// so a toggle sticks instead of being overlaid away.
const PLUGIN_TOGGLES: [(&str, &str, &str); 5] = [
    ("rtkEnabled", "rtkIntensity", "rtk"),
    ("cavemanEnabled", "cavemanLevel", "caveman"),
    ("ponytailEnabled", "ponytailLevel", "ponytail"),
    ("adhdEnabled", "adhdLevel", "adhd"),
    ("antislopEnabled", "antislopLevel", "antislop"),
];

/// `PUT|PATCH /api/settings`: merge the object key-by-key
/// into the raw map with Go's validation order (protected
/// keys, sessionTimeout, providerThinking,
/// hooks, numeric keys, blank-secret drop). The response body
/// is built by the caller through `settings_view` (the same
/// sanitized shape as GET); here it is a placeholder the
/// handler replaces.
#[allow(clippy::too_many_lines)] // validation sequence mirrors Go handler order
pub fn settings_write(raw: &Map<String, Value>, body: &str) -> WriteOutcome {
    let Some(mut updates) = object_body(body) else {
        // Go: body `null` is a no-op merge; anything else
        // unparsable/non-object is `invalid JSON`.
        if body.trim() == "null" {
            return ok(json!({ "status": "ok" }), raw.clone());
        }
        return error(400, "invalid JSON");
    };
    for key in SETTINGS_PROTECTED {
        if updates.contains_key(key) {
            return error(400, &format!("setting {key} is read-only"));
        }
    }
    if let Some(value) = updates.get("sessionTimeout") {
        let valid = value
            .as_str()
            .is_some_and(|v| matches!(v, "15m" | "1h" | "24h" | "7d" | "never"));
        if !valid {
            return error(400, "sessionTimeout must be one of 15m, 1h, 24h, 7d, never");
        }
    }
    // Auth fields are intercepted in lib.rs (1a-iii); strip
    // defensively so a password or login toggle can never
    // land in raw config.json through this core.
    updates.remove("newPassword");
    updates.remove("currentPassword");
    updates.remove("requireLogin");
    // Secret-shaped plants never land in raw config through
    // a settings write (mitmSudoEncrypted is protected
    // above; these drop silently like the auth fields).
    // kiloApiKey/localUpstreams/oidcClientSecret are the
    // legitimate stored secrets; sealed-pair keys pass
    // through so seal_raw_secrets refuses them by name.
    for key in crate::dashboard_api::SECRET_KEYS {
        if !matches!(
            key,
            "kiloApiKey"
                | "localUpstreams"
                | "oidcClientSecret"
                | "kiloApiKeyWrappedDek"
                | "kiloApiKeyCiphertext"
                | "password"
                | "tokenVersion"
                | "mitmSudoEncrypted"
                | "ssoLastTestOk"
                | "webhookSecret"
                | "tunnelToken"
                | "tunnelCfApiToken"
                | "tailscaleAuthKey"
        ) {
            updates.remove(key);
        }
    }
    if let Some(thinking) = updates.get_mut("providerThinking") {
        let Some(providers) = thinking.as_object_mut() else {
            return error(400, "providerThinking must be an object");
        };
        for (provider, entry) in providers.iter_mut() {
            let Some(entry) = entry.as_object_mut() else {
                return error(
                    400,
                    &format!("providerThinking[{provider}] must be an object"),
                );
            };
            if let Some(mode) = entry.get_mut("mode") {
                let canonical = mode
                    .as_str()
                    .map(|m| m.trim().to_ascii_lowercase())
                    .filter(|m| THINKING_MODES.contains(&m.as_str()));
                let Some(canonical) = canonical else {
                    return error(
                        400,
                        &format!(
                            "providerThinking[{provider}].mode must be one of {}",
                            THINKING_MODES.join(", ")
                        ),
                    );
                };
                *mode = json!(canonical);
            }
        }
    }
    for key in ["preCallHooks", "postCallHooks"] {
        let Some(value) = updates.get(key) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        let Some(hooks) = value.as_array() else {
            return error(400, &format!("setting {key} must be an array"));
        };
        for (index, hook) in hooks.iter().enumerate() {
            let Some(hook) = hook.as_object() else {
                return error(400, &format!("{key}[{index}] must be an object"));
            };
            if hook
                .get("url")
                .and_then(Value::as_str)
                .is_none_or(|url| url.trim().is_empty())
            {
                return error(400, &format!("{key}[{index}].url is required"));
            }
            if let Some(timeout) = hook.get("timeoutMs")
                && !timeout.is_null()
                && !timeout.is_number()
            {
                return error(400, &format!("{key}[{index}].timeoutMs must be a number"));
            }
            if let Some(blocking) = hook.get("blocking")
                && !blocking.is_null()
                && !blocking.is_boolean()
            {
                return error(400, &format!("{key}[{index}].blocking must be a boolean"));
            }
        }
    }
    for key in SETTINGS_NUMERIC {
        if let Some(value) = updates.get(key)
            && !value.is_null()
            && !value.is_number()
        {
            return error(400, &format!("setting {key} must be a number"));
        }
    }
    // 1b-0: webhook/tunnel/tailscale features do not exist
    // here, so their secrets are refused by name (501)
    // instead of stored unused; blank is the profile form's
    // routine no-op and drops.
    for key in [
        "webhookSecret",
        "tunnelToken",
        "tunnelCfApiToken",
        "tailscaleAuthKey",
    ] {
        match updates.get(key) {
            Some(Value::String(value)) if !value.trim().is_empty() => {
                return error(
                    501,
                    &format!(
                        "setting {key} is not supported: webhook/tunnel/tailscale secrets are not stored (named gap)"
                    ),
                );
            }
            Some(_) => {
                updates.remove(key);
            }
            None => {}
        }
    }
    // Blank secrets preserve the stored value (Go drops them
    // from the update instead of clearing).
    if updates
        .get("oidcClientSecret")
        .and_then(Value::as_str)
        .is_some_and(|v| v.trim().is_empty())
    {
        updates.remove("oidcClientSecret");
    }
    // codexPlanOrderTiers: non-array drops the key; array is
    // lowercased/trimmed/deduped, unknown tiers dropped.
    if let Some(value) = updates.get("codexPlanOrderTiers").cloned() {
        match value.as_array() {
            None => {
                updates.remove("codexPlanOrderTiers");
            }
            Some(tiers) => {
                let mut kept: Vec<Value> = Vec::new();
                for tier in tiers.iter().filter_map(Value::as_str) {
                    let tier = tier.trim().to_ascii_lowercase();
                    if matches!(
                        tier.as_str(),
                        "free" | "plus" | "pro" | "team" | "enterprise"
                    ) && !kept.iter().any(|k| k.as_str() == Some(&tier))
                    {
                        kept.push(json!(tier));
                    }
                }
                updates.insert("codexPlanOrderTiers".to_string(), Value::Array(kept));
            }
        }
    }
    let mut next = raw.clone();
    // A written toggle must not leave its stale flat key in
    // raw: persist expands nested `plugins` to flat only
    // when the flat key is absent (C1 canonical-wins), so a
    // leftover flat `cavemanLevel=wenyan-ultra` shadowed a
    // later PUT `full` and the restart read wenyan back
    // (device nit c8aabd9). Drop the flat twin (any case,
    // the loader folds) for each field actually written;
    // untouched fields keep their flat value as effective.
    let drop_flat = |next: &mut Map<String, Value>, key: &str| {
        next.retain(|existing, _| !existing.eq_ignore_ascii_case(key));
    };
    // Same shadowing via a wholesale nested `plugins`
    // update: fields it carries supersede their flat twins.
    if let Some(plugins) = updates.get("plugins").and_then(Value::as_object) {
        for (enabled_key, level_key, plugin) in PLUGIN_TOGGLES {
            if let Some(entry) = plugins.get(plugin).and_then(Value::as_object) {
                if entry.contains_key("enabled") {
                    drop_flat(&mut next, enabled_key);
                }
                if entry.contains_key("level") {
                    drop_flat(&mut next, level_key);
                }
            }
        }
    }
    // Plugin toggles land in raw `plugins` (the overlay
    // source), not as flat keys the view would shadow.
    for (enabled_key, level_key, plugin) in PLUGIN_TOGGLES {
        let enabled = updates.remove(enabled_key);
        let level = updates.remove(level_key);
        if enabled.is_none() && level.is_none() {
            continue;
        }
        if enabled.as_ref().is_some_and(Value::is_boolean) {
            drop_flat(&mut next, enabled_key);
        }
        if level.as_ref().is_some_and(Value::is_string) {
            drop_flat(&mut next, level_key);
        }
        let plugins = raw_object_mut(&mut next, "plugins");
        let entry = raw_object_mut(plugins, plugin);
        if let Some(enabled) = enabled.and_then(|v| v.as_bool()) {
            entry.insert("enabled".to_string(), json!(enabled));
        }
        if let Some(level) = level.and_then(|v| v.as_str().map(str::to_string)) {
            // Caveman wenyan levels pass through (T1a);
            // every other plugin keeps lite/full/ultra.
            let level = match level.as_str() {
                "minimal" | "lite" => "lite",
                "aggressive" | "ultra" => "ultra",
                "wenyan-lite" | "wenyan" | "wenyan-full" | "wenyan-ultra"
                    if plugin == "caveman" =>
                {
                    level.as_str()
                }
                _ => "full",
            };
            entry.insert("level".to_string(), json!(level));
        }
    }
    for (key, value) in updates {
        next.insert(key, value);
    }
    ok(json!({ "status": "ok" }), next)
}

// ---------- combos ----------

/// Stored combo rows from raw `combos` (`[{name, models}]`).
fn combo_rows(raw: &Map<String, Value>) -> Vec<(String, Vec<String>)> {
    let Some(rows) = raw.get("combos").and_then(Value::as_array) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(Value::as_object)
        .filter_map(|row| {
            let name = row.get("name")?.as_str()?.to_string();
            let models = row
                .get("models")
                .and_then(Value::as_array)
                .map_or_default(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                });
            Some((name, models))
        })
        .collect()
}

fn store_combo_rows(raw: &mut Map<String, Value>, rows: &[(String, Vec<String>)]) {
    raw.insert(
        "combos".to_string(),
        Value::Array(
            rows.iter()
                .map(|(name, models)| json!({ "name": name, "models": models }))
                .collect(),
        ),
    );
}

/// `normalizeComboModelIDs`: array, or JSON-array string;
/// entries are non-blank strings (verbatim) or legacy
/// `{fullModel}` / `{provider, model}` / `{model}` objects.
fn normalize_combo_models(value: &Value) -> Option<Vec<String>> {
    let items: Vec<Value> = match value {
        Value::Array(items) => items.clone(),
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Array(items)) => items,
            _ => return None,
        },
        _ => return None,
    };
    let mut out = Vec::new();
    for item in &items {
        let id = match item {
            Value::String(text) if !text.trim().is_empty() => text.clone(),
            Value::Object(obj) => {
                if let Some(full) = obj.get("fullModel").and_then(Value::as_str) {
                    full.to_string()
                } else if let (Some(provider), Some(model)) = (
                    obj.get("provider").and_then(Value::as_str),
                    obj.get("model").and_then(Value::as_str),
                ) {
                    format!("{provider}/{model}")
                } else {
                    let model = obj.get("model").and_then(Value::as_str)?;
                    model.to_string()
                }
            }
            _ => return None,
        };
        if id.trim().is_empty() {
            return None;
        }
        out.push(id);
    }
    Some(out)
}

/// Alias-collision guard for combo names (Go 409 flat body).
fn alias_conflict(raw: &Map<String, Value>, name: &str) -> Option<WriteOutcome> {
    let aliases = raw_object(raw, "modelAliases")?;
    if !aliases.contains_key(name.trim()) {
        return None;
    }
    let detail = format!(
        "a model alias \"{}\" already resolves this name, and a combo is consulted before an alias, so the alias would be unreachable; rename one of them",
        name.trim()
    );
    Some(WriteOutcome {
        status: 409,
        body: json!({
            "error": detail,
            "code": "MODEL_ALIAS_CONFLICT",
            "name": name.trim(),
            "details": detail,
        }),
        raw: None,
    })
}

fn combo_name_conflict(raw: &Map<String, Value>, alias: &str) -> Option<WriteOutcome> {
    if !combo_rows(raw).iter().any(|(name, _)| name == alias) {
        return None;
    }
    let detail = format!(
        "a combo named \"{alias}\" already answers to this name, and a bare request for \"{alias}\" is the combo, so the model alias would never be reached; rename one of them"
    );
    Some(WriteOutcome {
        status: 409,
        body: json!({
            "error": detail,
            "code": "COMBO_NAME_CONFLICT",
            "name": alias,
            "details": detail,
        }),
        raw: None,
    })
}

/// Validate + normalize smart rules; `Err` is the flat 400.
#[allow(clippy::too_many_lines)] // validation sequence mirrors Go handler order
#[allow(clippy::result_large_err)] // outcome is the error body
fn normalize_rules(value: &Value) -> Result<Vec<Value>, WriteOutcome> {
    let items: Vec<Value> = match value {
        Value::Array(items) => items.clone(),
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Array(items)) => items,
            _ => {
                return Err(flat_error(
                    400,
                    "smart: rules must be an array of rule objects: invalid JSON",
                    "INVALID_RULE",
                ));
            }
        },
        _ => {
            return Err(flat_error(
                400,
                "smart: rules must be an array of rule objects: not an array",
                "INVALID_RULE",
            ));
        }
    };
    let mut out = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Some(rule) = item.as_object() else {
            return Err(flat_error(
                400,
                "smart: rules must be an array of rule objects: rule is not an object",
                "INVALID_RULE",
            ));
        };
        let pattern = str_field(rule, "pattern").unwrap_or_default().trim();
        if pattern.is_empty() {
            return Err(flat_error(400, "a rule needs a pattern", "EMPTY_PATTERN"));
        }
        if pattern.starts_with('!') || pattern.starts_with('-') {
            return Err(flat_error(
                400,
                "a pattern may not start with \"!\" or \"-\"; set effect to \"exclude\" instead",
                "INVALID_RULE_PATTERN",
            ));
        }
        let mode = str_field(rule, "mode")
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or("glob");
        if !matches!(mode, "glob" | "keyword" | "regex") {
            return Err(flat_error(
                400,
                "mode must be one of \"glob\", \"keyword\", \"regex\"",
                "INVALID_RULE_MODE",
            ));
        }
        if mode == "glob" && pattern.split('/').any(|segment| segment == "!") {
            return Err(flat_error(
                400,
                "bare ! glob segment is not allowed",
                "INVALID_RULE_PATTERN",
            ));
        }
        if mode == "regex" {
            let Some(expr) = pattern.strip_prefix("re:") else {
                return Err(flat_error(
                    400,
                    "a regex pattern must start with \"re:\"",
                    "INVALID_REGEX",
                ));
            };
            if regex_lite(expr).is_none() {
                return Err(flat_error(
                    400,
                    &format!(
                        "regex does not compile: error parsing regexp: missing closing ]: `{expr}`"
                    ),
                    "INVALID_REGEX",
                ));
            }
        }
        let effect = str_field(rule, "effect")
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .unwrap_or("include");
        if !matches!(effect, "include" | "exclude") {
            return Err(flat_error(
                400,
                "effect must be \"include\" or \"exclude\"",
                "INVALID_RULE_EFFECT",
            ));
        }
        let max_members = rule.get("maxMembers").and_then(Value::as_i64).unwrap_or(20);
        if max_members < 0 {
            return Err(flat_error(
                400,
                "maxMembers may not be negative (0 means unlimited)",
                "INVALID_RULE_LIMIT",
            ));
        }
        let id = str_field(rule, "id")
            .map(str::trim)
            .filter(|i| !i.is_empty())
            .map_or_else(|| format!("r{}", index + 1), str::to_string);
        let enabled = rule.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        let mut normalized = json!({
            "id": id,
            "pattern": pattern,
            "mode": mode,
            "effect": effect,
            "enabled": enabled,
            "maxMembers": max_members,
            "allKinds": rule
                .get("allKinds")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
        {
            let key = "allKinds";
            if let Some(value) = rule.get(key) {
                normalized[key] = value.clone();
            }
        }
        for key in ["resolved", "excluded"] {
            if let Some(items) = rule.get(key).and_then(Value::as_array) {
                let mut kept: Vec<Value> = Vec::new();
                for item in items.iter().filter_map(Value::as_str) {
                    let item = item.trim();
                    if !item.is_empty() && !kept.iter().any(|k| k.as_str() == Some(item)) {
                        kept.push(json!(item));
                    }
                }
                normalized[key] = Value::Array(kept);
            }
        }
        out.push(normalized);
    }
    Ok(out)
}

/// Minimal regex validity check + matcher for smart rules:
/// the patterns operators write (`.*`, classes, anchors,
/// alternation) via a tiny backtracking engine. Returns
/// `None` for an uncompilable pattern.
fn regex_lite(pattern: &str) -> Option<()> {
    // Compile check only: balanced groups/classes/escapes.
    let mut chars = pattern.chars().peekable();
    let mut depth = 0_i32;
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                chars.next()?;
            }
            '[' => {
                let mut closed = false;
                while let Some(inner) = chars.next() {
                    if inner == '\\' {
                        chars.next();
                    } else if inner == ']' {
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return None;
                }
            }
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    (depth == 0).then_some(())
}

/// Glob match: `*` any run (incl. `/`), `?` one char,
/// case-insensitive like Go's smart matcher.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let text: Vec<char> = text.to_ascii_lowercase().chars().collect();
    glob_at(&pattern, &text)
}

fn glob_at(pattern: &[char], text: &[char]) -> bool {
    match pattern.first() {
        None => text.is_empty(),
        Some('*') => {
            glob_at(&pattern[1..], text) || (!text.is_empty() && glob_at(pattern, &text[1..]))
        }
        Some('?') => !text.is_empty() && glob_at(&pattern[1..], &text[1..]),
        Some(ch) => text.first() == Some(ch) && glob_at(&pattern[1..], &text[1..]),
    }
}

fn rule_matches(rule: &Value, candidate: &str) -> bool {
    let pattern = rule.get("pattern").and_then(Value::as_str).unwrap_or("");
    match rule.get("mode").and_then(Value::as_str).unwrap_or("glob") {
        "keyword" => candidate
            .to_ascii_lowercase()
            .contains(&pattern.to_ascii_lowercase()),
        "regex" => pattern
            .strip_prefix("re:")
            .is_some_and(|expr| regex_search(expr, candidate)),
        _ => glob_match(pattern, candidate),
    }
}

/// Substring regex search over the supported subset:
/// literals, `.`, `.*`, `.+`, classes `[...]`, anchors,
/// `|` alternation, `\d\w\s` escapes, `?`/`+`/`*` on atoms.
fn regex_search(pattern: &str, text: &str) -> bool {
    for alternative in split_alternatives(pattern) {
        let (anchored_start, alternative) = match alternative.strip_prefix('^') {
            Some(rest) => (true, rest),
            None => (false, alternative.as_str()),
        };
        let (anchored_end, alternative) = match alternative.strip_suffix('$') {
            Some(rest) if !rest.ends_with('\\') => (true, rest),
            _ => (false, alternative),
        };
        let atoms = parse_atoms(alternative);
        let text_chars: Vec<char> = text.chars().collect();
        let starts: Vec<usize> = if anchored_start {
            vec![0]
        } else {
            (0..=text_chars.len()).collect()
        };
        for start in starts {
            if match_atoms(&atoms, &text_chars[start..], anchored_end) {
                return true;
            }
        }
    }
    false
}

fn split_alternatives(pattern: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = pattern.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                let current = out.last_mut().expect("one alternative");
                current.push('\\');
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            '|' => out.push(String::new()),
            _ => out.last_mut().expect("one alternative").push(ch),
        }
    }
    out
}

#[derive(Clone)]
enum Atom {
    Char(char),
    Any,
    Class(Vec<(char, char)>, bool),
    Digit,
    Word,
    Space,
}

fn parse_atoms(pattern: &str) -> Vec<(Atom, char)> {
    // (atom, quantifier: '1' | '?' | '*' | '+')
    let mut atoms = Vec::new();
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        let atom = match ch {
            '.' => Atom::Any,
            '\\' => match chars.next() {
                Some('d') => Atom::Digit,
                Some('w') => Atom::Word,
                Some('s') => Atom::Space,
                Some(other) => Atom::Char(other),
                None => Atom::Char('\\'),
            },
            '[' => {
                let negate = matches!(chars.peek(), Some('^'));
                if negate {
                    chars.next();
                }
                let mut ranges = Vec::new();
                let mut prev: Option<char> = None;
                while let Some(inner) = chars.next() {
                    if inner == ']' && prev.is_some() {
                        break;
                    }
                    if inner == '-'
                        && let (Some(lo), Some(hi)) = (prev, chars.next())
                    {
                        ranges.push((lo, hi));
                        prev = None;
                        continue;
                    }
                    if let Some(p) = prev {
                        ranges.push((p, p));
                    }
                    prev = Some(inner);
                }
                if let Some(p) = prev {
                    ranges.push((p, p));
                }
                Atom::Class(ranges, negate)
            }
            '(' | ')' => continue,
            other => Atom::Char(other),
        };
        let quantifier = match chars.peek() {
            Some(q @ ('?' | '*' | '+')) => {
                let q = *q;
                chars.next();
                q
            }
            _ => '1',
        };
        atoms.push((atom, quantifier));
    }
    atoms
}

fn atom_matches(atom: &Atom, ch: char) -> bool {
    match atom {
        Atom::Char(expected) => *expected == ch,
        Atom::Any => true,
        Atom::Digit => ch.is_ascii_digit(),
        Atom::Word => ch.is_ascii_alphanumeric() || ch == '_',
        Atom::Space => ch.is_whitespace(),
        Atom::Class(ranges, negate) => {
            ranges.iter().any(|(lo, hi)| *lo <= ch && ch <= *hi) != *negate
        }
    }
}

fn match_atoms(atoms: &[(Atom, char)], text: &[char], anchored_end: bool) -> bool {
    match atoms.first() {
        None => !anchored_end || text.is_empty(),
        Some((atom, quantifier)) => match quantifier {
            '?' => {
                match_atoms(&atoms[1..], text, anchored_end)
                    || (!text.is_empty()
                        && atom_matches(atom, text[0])
                        && match_atoms(&atoms[1..], &text[1..], anchored_end))
            }
            '*' | '+' => {
                let mut consumed = 0;
                loop {
                    if (*quantifier == '*' || consumed > 0)
                        && match_atoms(&atoms[1..], &text[consumed..], anchored_end)
                    {
                        return true;
                    }
                    if consumed < text.len() && atom_matches(atom, text[consumed]) {
                        consumed += 1;
                    } else {
                        return false;
                    }
                }
            }
            _ => {
                !text.is_empty()
                    && atom_matches(atom, text[0])
                    && match_atoms(&atoms[1..], &text[1..], anchored_end)
            }
        },
    }
}

/// Apply rules to candidates: include rules claim matches
/// (capped per rule), exclude rules remove claims. Returns
/// (claimed in candidate order, per-rule report).
fn apply_rules(rules: &[Value], candidates: &[String]) -> (Vec<String>, Vec<Value>) {
    let mut claimed: Vec<String> = Vec::new();
    let mut report = Vec::new();
    for rule in rules {
        let enabled = rule.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        let effect = rule
            .get("effect")
            .and_then(Value::as_str)
            .unwrap_or("include");
        let cap = rule.get("maxMembers").and_then(Value::as_i64).unwrap_or(20);
        let matched: Vec<&String> = if enabled {
            candidates
                .iter()
                .filter(|candidate| rule_matches(rule, candidate))
                .collect()
        } else {
            Vec::new()
        };
        let mut applied = 0_i64;
        let mut capped = false;
        if effect == "exclude" {
            for candidate in &matched {
                if claimed.iter().any(|c| c == *candidate) {
                    claimed.retain(|c| c != *candidate);
                    applied += 1;
                }
            }
        } else {
            for candidate in &matched {
                if cap > 0 && applied >= cap {
                    capped = true;
                    break;
                }
                if !claimed.iter().any(|c| c == *candidate) {
                    claimed.push((*candidate).clone());
                    applied += 1;
                }
            }
        }
        report.push(json!({
            "id": rule.get("id").cloned().unwrap_or_else(|| json!("")),
            "matched": matched.len(),
            "applied": applied,
            "capped": capped,
        }));
    }
    // Candidate order, not claim order.
    claimed.sort_by_key(|id| {
        candidates
            .iter()
            .position(|c| c == id)
            .unwrap_or(usize::MAX)
    });
    (claimed, report)
}

fn combo_meta<'a>(raw: &'a Map<String, Value>, name: &str) -> Option<&'a Map<String, Value>> {
    raw_object(raw, "comboMeta")?.get(name)?.as_object()
}

fn set_combo_strategy(raw: &mut Map<String, Value>, name: &str, strategy: &str) {
    // Go stores non-default strategies in settings
    // `comboStrategies` with a `fallbackStrategy` mirror;
    // the default leaves no entry.
    if strategy == "fallback" {
        if let Some(strategies) = raw
            .get_mut("comboStrategies")
            .and_then(Value::as_object_mut)
        {
            strategies.remove(name);
        }
        return;
    }
    let strategies = raw_object_mut(raw, "comboStrategies");
    let entry = raw_object_mut(strategies, name);
    entry.insert("strategy".to_string(), json!(strategy));
    entry.insert("fallbackStrategy".to_string(), json!(strategy));
}

/// Shared create/update field handling. `existing` is the
/// stored row on update.
#[allow(clippy::too_many_lines)]
fn combo_write(
    raw: &Map<String, Value>,
    body: &str,
    existing: Option<&(String, Vec<String>)>,
) -> WriteOutcome {
    let Some(payload) = object_body(body) else {
        return error(400, "invalid JSON");
    };
    // Typed fields: wrong JSON types are Go decode errors.
    for key in ["name", "kind", "strategy", "customPrompt"] {
        if let Some(value) = payload.get(key)
            && !value.is_null()
            && !value.is_string()
        {
            return error(400, "invalid JSON");
        }
    }
    if let Some(codes) = payload.get("fallbackStatusCodes")
        && !codes.is_null()
        && (!codes.is_array()
            || codes
                .as_array()
                .is_some_and(|items| items.iter().any(|i| !i.is_i64())))
    {
        return error(400, "invalid JSON");
    }
    let name = str_field(&payload, "name").unwrap_or_default();
    let is_create = existing.is_none();
    if is_create && name.is_empty() {
        return error(400, "missing combo name");
    }
    let kind = str_field(&payload, "kind").unwrap_or_default();
    if is_create && kind == "variant" {
        return error(
            400,
            "variant combos are generated by POST /api/variants; use that endpoint",
        );
    }
    let final_name = if name.is_empty() {
        existing.map_or("", |(name, _)| name.as_str())
    } else {
        name
    }
    .to_string();
    let models = match payload.get("models") {
        None | Some(Value::Null) => {
            if is_create {
                Some(Vec::new())
            } else {
                None
            }
        }
        Some(value) => match normalize_combo_models(value) {
            Some(models) => Some(models),
            None => return error(400, "models must contain valid model IDs"),
        },
    };
    let rules = match payload.get("matchRules") {
        None | Some(Value::Null) => None,
        Some(value) => match normalize_rules(value) {
            Ok(rules) => Some(rules),
            Err(outcome) => return outcome,
        },
    };
    let fallback_codes = match payload.get("fallbackStatusCodes") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            let mut codes = Vec::new();
            for item in items {
                let code = item.as_i64().unwrap_or_default();
                if !(100..=599).contains(&code) {
                    return error(
                        400,
                        &format!("fallbackStatusCodes must be HTTP status codes, got {code}"),
                    );
                }
                codes.push(code);
            }
            Some(codes)
        }
        Some(_) => return error(400, "invalid JSON"),
    };
    if (is_create || final_name != existing.map_or("", |(name, _)| name.as_str()))
        && let Some(conflict) = alias_conflict(raw, &final_name)
    {
        return conflict;
    }
    let mut rows = combo_rows(raw);
    if is_create && rows.iter().any(|(name, _)| name == &final_name) {
        return error(
            500,
            &format!(
                "create combo {final_name}: constraint failed: UNIQUE constraint failed: combos.name (2067)"
            ),
        );
    }
    let final_models =
        models.unwrap_or_else(|| existing.map_or_else(Vec::new, |(_, models)| models.clone()));
    if is_create {
        rows.push((final_name.clone(), final_models));
    } else if let Some(row) = rows
        .iter_mut()
        .find(|(name, _)| Some(name.as_str()) == existing.map(|(n, _)| n.as_str()))
    {
        row.0.clone_from(&final_name);
        row.1 = final_models;
    }
    let mut next = raw.clone();
    store_combo_rows(&mut next, &rows);
    // Strategy: payload, else resolved existing, else fallback.
    let strategy = str_field(&payload, "strategy")
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            existing.and_then(|(old_name, _)| {
                raw_object(raw, "comboStrategies")
                    .and_then(|s| s.get(old_name))
                    .and_then(Value::as_object)
                    .and_then(|entry| entry.get("strategy"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
        })
        .unwrap_or_else(|| "fallback".to_string());
    set_combo_strategy(&mut next, &final_name, &strategy);
    // Meta: kind/customPrompt/matchRules/fallbackStatusCodes.
    // customPrompt always overwrites on update (Go quirk).
    let old_meta = existing
        .and_then(|(old_name, _)| combo_meta(raw, old_name))
        .cloned()
        .unwrap_or_default();
    let mut meta = old_meta;
    if !kind.is_empty() {
        meta.insert("kind".to_string(), json!(kind));
    }
    let custom_prompt = str_field(&payload, "customPrompt").unwrap_or_default();
    if custom_prompt.is_empty() {
        meta.remove("customPrompt");
    } else {
        meta.insert("customPrompt".to_string(), json!(custom_prompt));
    }
    if let Some(rules) = rules {
        if rules.is_empty() {
            meta.remove("matchRules");
        } else {
            meta.insert("matchRules".to_string(), Value::Array(rules));
        }
    }
    if let Some(codes) = fallback_codes {
        if codes.is_empty() {
            meta.remove("fallbackStatusCodes");
        } else {
            meta.insert("fallbackStatusCodes".to_string(), json!(codes));
        }
    }
    if let Some((old_name, _)) = existing
        && *old_name != final_name
        && let Some(all) = next.get_mut("comboMeta").and_then(Value::as_object_mut)
    {
        all.remove(old_name);
    }
    if meta.is_empty() {
        if let Some(all) = next.get_mut("comboMeta").and_then(Value::as_object_mut) {
            all.remove(&final_name);
        }
    } else {
        raw_object_mut(&mut next, "comboMeta").insert(final_name.clone(), Value::Object(meta));
    }
    ok(json!({ "status": "ok", "id": final_name }), next)
}

/// `POST /api/combos`.
pub fn combo_create(raw: &Map<String, Value>, body: &str) -> WriteOutcome {
    combo_write(raw, body, None)
}

/// `PUT /api/combos/{id}` (id is the combo name here).
pub fn combo_update(raw: &Map<String, Value>, id: &str, body: &str) -> WriteOutcome {
    if id.is_empty() {
        return error(400, "missing combo id");
    }
    if object_body(body).is_none() {
        return error(400, "invalid JSON");
    }
    let rows = combo_rows(raw);
    let Some(existing) = rows.iter().find(|(name, _)| name == id) else {
        return error(404, "combo not found");
    };
    combo_write(raw, body, Some(existing))
}

/// `DELETE /api/combos/{id}`: no existence check in Go.
pub fn combo_delete(raw: &Map<String, Value>, id: &str) -> WriteOutcome {
    if id.is_empty() {
        return error(400, "missing combo id");
    }
    let mut next = raw.clone();
    let rows: Vec<(String, Vec<String>)> = combo_rows(raw)
        .into_iter()
        .filter(|(name, _)| name != id)
        .collect();
    store_combo_rows(&mut next, &rows);
    if let Some(all) = next.get_mut("comboMeta").and_then(Value::as_object_mut) {
        all.remove(id);
    }
    ok(json!({ "status": "ok", "id": id }), next)
}

fn stored_rules(raw: &Map<String, Value>, name: &str) -> Vec<Value> {
    combo_meta(raw, name)
        .and_then(|meta| meta.get("matchRules"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Smart preview/load shared core. `candidates` are the
/// catalog ids rules can claim (bare ids, as published).
#[allow(clippy::too_many_lines)] // validation sequence mirrors Go handler order
pub fn combo_smart(
    raw: &Map<String, Value>,
    id: &str,
    body: &str,
    candidates: &[String],
    load: bool,
) -> WriteOutcome {
    if id.is_empty() {
        return error(400, "missing combo id");
    }
    let rows = combo_rows(raw);
    let Some((name, members)) = rows
        .iter()
        .find(|(name, _)| name == id)
        .map(|(name, members)| (name.clone(), members.clone()))
    else {
        return error(404, "combo not found");
    };
    let payload = if body.trim().is_empty() {
        Map::new()
    } else {
        match object_body(body) {
            Some(map) => map,
            None => return error(400, "failed to read body"),
        }
    };
    let rules = match payload.get("matchRules") {
        None => stored_rules(raw, &name),
        Some(Value::Null) => Vec::new(),
        Some(value) => match normalize_rules(value) {
            Ok(rules) => rules,
            Err(outcome) => return outcome,
        },
    };
    let (claimed, report) = apply_rules(&rules, candidates);
    // Hand-pinned members (not claimed by any rule, present in
    // stored list) stay; claimed join; unclaimed rule members
    // from the previous claim set leave. Without a stored
    // claim set, preview diffs claimed vs members directly.
    let previous_claimed: Vec<String> = combo_meta(raw, &name)
        .and_then(|meta| meta.get("claimed"))
        .and_then(Value::as_array)
        .map_or_default(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });
    let mut merged: Vec<String> = members
        .iter()
        .filter(|member| {
            !previous_claimed.iter().any(|c| c == *member) || claimed.iter().any(|c| c == *member)
        })
        .cloned()
        .collect();
    for candidate in &claimed {
        if !merged.iter().any(|m| m == candidate) {
            merged.push(candidate.clone());
        }
    }
    let added: Vec<String> = merged
        .iter()
        .filter(|m| !members.iter().any(|old| old == *m))
        .cloned()
        .collect();
    let removed: Vec<String> = members
        .iter()
        .filter(|m| !merged.iter().any(|new| new == *m))
        .cloned()
        .collect();
    if !load {
        let null_if_empty = |items: &[String]| {
            if items.is_empty() {
                Value::Null
            } else {
                json!(items)
            }
        };
        let _ = null_if_empty;
        return ok_no_write(json!({
            "combo": name,
            "candidates": candidates.len(),
            "models": merged,
            "added": added,
            "removed": removed,
            "rules": report,
        }));
    }
    if added.is_empty() && removed.is_empty() {
        return ok_no_write(json!({
            "combo": name,
            "added": [],
            "removed": [],
            "models": members,
            "changed": false,
        }));
    }
    let mut next = raw.clone();
    let mut rows = rows;
    if let Some(row) = rows.iter_mut().find(|(row_name, _)| *row_name == name) {
        row.1.clone_from(&merged);
    }
    store_combo_rows(&mut next, &rows);
    let meta = raw_object_mut(raw_object_mut(&mut next, "comboMeta"), &name);
    if rules.is_empty() {
        meta.remove("matchRules");
    } else {
        meta.insert("matchRules".to_string(), Value::Array(rules));
    }
    meta.insert("claimed".to_string(), json!(claimed));
    ok(
        json!({
            "combo": name,
            "added": added,
            "removed": removed,
            "models": merged,
            "changed": true,
        }),
        next,
    )
}

/// `POST /api/combos/reconcile[?id=]`: apply stored rules to
/// every combo (or one); unknown id is not an error.
pub fn combo_reconcile(
    raw: &Map<String, Value>,
    id: Option<&str>,
    candidates: &[String],
) -> WriteOutcome {
    let mut next = raw.clone();
    let mut reconciled = 0;
    let mut added_all: Vec<String> = Vec::new();
    let mut removed_all: Vec<String> = Vec::new();
    let names: Vec<String> = combo_rows(raw)
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| id.is_none_or(|wanted| wanted.trim() == name))
        .collect();
    for name in names {
        if stored_rules(&next, &name).is_empty() {
            continue;
        }
        let outcome = combo_smart(&next, &name, "{}", candidates, true);
        if let Some(updated) = outcome.raw {
            reconciled += 1;
            if let Some(added) = outcome.body.get("added").and_then(Value::as_array) {
                added_all.extend(added.iter().filter_map(Value::as_str).map(str::to_string));
            }
            if let Some(removed) = outcome.body.get("removed").and_then(Value::as_array) {
                removed_all.extend(removed.iter().filter_map(Value::as_str).map(str::to_string));
            }
            next = updated;
        }
    }
    let null_if_empty = |items: &[String]| {
        if items.is_empty() {
            Value::Null
        } else {
            json!(items)
        }
    };
    let _ = null_if_empty;
    let body = json!({
        "status": "ok",
        "reconciled": reconciled,
        "added": added_all,
        "removed": removed_all,
    });
    if reconciled == 0 {
        ok_no_write(body)
    } else {
        ok(body, next)
    }
}

// ---------- models ----------

/// Go `validateModelID` reason, or `None` when valid.
fn model_id_error(id: &str) -> Option<&'static str> {
    if id.is_empty() {
        return Some("model id is required");
    }
    if id.chars().count() > 200 {
        return Some("model id exceeds 200 characters");
    }
    if id
        .chars()
        .any(|c| matches!(c, ' ' | '\t' | '\r' | '\n' | ',' | ';'))
    {
        return Some("whitespace, comma and semicolon separate ids; this id was never split");
    }
    if id
        .chars()
        .any(|c| matches!(c, '|' | '"' | '\'' | '\\' | '<' | '>' | '`'))
    {
        return Some("model id contains a forbidden character");
    }
    if id.starts_with('/') || id.ends_with('/') {
        return Some("an id cannot start or end with a slash");
    }
    if id.contains("//") {
        return Some("an id cannot contain consecutive slashes");
    }
    None
}

fn invalid_id(id: &str, reason: &str) -> WriteOutcome {
    WriteOutcome {
        status: 400,
        body: json!({ "error": reason, "code": "INVALID_ID", "id": id }),
        raw: None,
    }
}

fn sanitize_upstream_model_id(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.chars().count() > 256 || trimmed.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
        String::new()
    } else {
        trimmed.to_string()
    }
}

/// Custom rows as the object map the reads consume
/// (`{key: row}`); an array-form store is keyed by
/// `providerAlias|id|type` on first write.
fn custom_map(raw: &Map<String, Value>) -> Map<String, Value> {
    match raw.get("customModels") {
        Some(Value::Object(map)) => map.clone(),
        Some(Value::Array(rows)) => {
            let mut map = Map::new();
            for row in rows.iter().filter_map(Value::as_object) {
                let alias = str_field(row, "providerAlias").unwrap_or_default();
                let id = str_field(row, "id").unwrap_or_default();
                let kind = str_field(row, "type").unwrap_or("llm");
                if !id.is_empty() {
                    map.insert(format!("{alias}|{id}|{kind}"), Value::Object(row.clone()));
                }
            }
            map
        }
        _ => Map::new(),
    }
}

/// Append ids to `disabledModels[provider]` (delete side
/// effect in Go), deduped, order preserved.
fn append_disabled(raw: &mut Map<String, Value>, provider: &str, ids: &[String]) {
    if provider.is_empty() || ids.is_empty() {
        return;
    }
    let buckets = raw_object_mut(raw, "disabledModels");
    let mut current: Vec<String> = buckets
        .get(provider)
        .and_then(Value::as_array)
        .map_or_default(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });
    for id in ids {
        if !current.iter().any(|c| c == id) {
            current.push(id.clone());
        }
    }
    buckets.insert(provider.to_string(), json!(current));
}

/// `POST /api/models/custom` single + bulk (a `models` key
/// diverts to bulk, as in Go).
#[allow(clippy::too_many_lines)] // validation sequence mirrors Go handler order
pub fn custom_model_write(raw: &Map<String, Value>, body: &str) -> WriteOutcome {
    let Some(payload) = object_body(body) else {
        return error(400, "invalid JSON");
    };
    if payload.contains_key("models") {
        return custom_models_bulk(raw, &payload);
    }
    let key = if let Some(key) = str_field(&payload, "key").filter(|k| !k.is_empty()) {
        key.to_string()
    } else {
        let alias = str_field(&payload, "providerAlias").unwrap_or_default();
        let id = str_field(&payload, "id").unwrap_or_default();
        if !alias.is_empty() {
            let kind = str_field(&payload, "type")
                .filter(|t| !t.is_empty())
                .unwrap_or("llm");
            format!("{alias}|{id}|{kind}")
        } else if !id.is_empty() {
            id.to_string()
        } else {
            return error(400, "missing custom model key or id");
        }
    };
    let model_id = str_field(&payload, "id")
        .filter(|id| !id.is_empty())
        .map_or_else(
            || {
                key.split('|')
                    .nth(1)
                    .filter(|segment| !segment.is_empty())
                    .unwrap_or(&key)
                    .to_string()
            },
            str::to_string,
        );
    if let Some(reason) = model_id_error(&model_id) {
        return invalid_id(&model_id, reason);
    }
    // Stored row: `value` object/string-parsed, else the
    // whole body. A bare string value that is not an object
    // stores as `{id, name}` so reads can see the row.
    let mut row: Map<String, Value> = match payload.get("value") {
        Some(Value::Object(value)) => value.clone(),
        Some(Value::String(text)) => {
            if let Ok(Value::Object(value)) = serde_json::from_str::<Value>(text) {
                value
            } else {
                let mut row = Map::new();
                row.insert("id".to_string(), json!(model_id));
                row
            }
        }
        Some(other) => {
            let mut row = Map::new();
            row.insert("id".to_string(), json!(model_id));
            row.insert("value".to_string(), other.clone());
            row
        }
        None => payload.clone(),
    };
    row.entry("id".to_string())
        .or_insert_with(|| json!(model_id));
    if let Some(upstream) = row
        .get("upstreamModelId")
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        row.insert(
            "upstreamModelId".to_string(),
            json!(sanitize_upstream_model_id(&upstream)),
        );
    }
    // extraBody: only openrouter, JSON object <= 8192 bytes;
    // null/"" deletes.
    if let Some(extra) = row
        .get("extraBody")
        .cloned()
        .or_else(|| payload.get("extraBody").cloned())
    {
        if extra.is_null() || extra.as_str() == Some("") {
            row.remove("extraBody");
        } else {
            let alias = str_field(&row, "providerAlias")
                .or_else(|| str_field(&payload, "providerAlias"))
                .unwrap_or_default();
            let canonical = match alias {
                "or" => "openrouter",
                other => other,
            };
            if canonical != "openrouter" {
                return WriteOutcome {
                    status: 400,
                    body: json!({
                        "error": "extraBody is only supported for openrouter custom models",
                        "code": "INVALID_EXTRA_BODY",
                        "id": model_id,
                    }),
                    raw: None,
                };
            }
            let parsed = match &extra {
                Value::Object(_) => Some(extra.clone()),
                Value::String(text) => serde_json::from_str::<Value>(text).ok(),
                _ => None,
            };
            match parsed {
                Some(Value::Object(object)) => {
                    if Value::Object(object.clone()).to_string().len() > 8192 {
                        return WriteOutcome {
                            status: 400,
                            body: json!({
                                "error": "extraBody exceeds 8192 bytes",
                                "code": "INVALID_EXTRA_BODY",
                                "id": model_id,
                            }),
                            raw: None,
                        };
                    }
                    row.insert("extraBody".to_string(), Value::Object(object));
                }
                _ => {
                    return WriteOutcome {
                        status: 400,
                        body: json!({
                            "error": "extraBody must be a JSON object",
                            "code": "INVALID_EXTRA_BODY",
                            "id": model_id,
                        }),
                        raw: None,
                    };
                }
            }
        }
    }
    let mut next = raw.clone();
    let mut map = custom_map(raw);
    map.insert(key.clone(), Value::Object(row));
    next.insert("customModels".to_string(), Value::Object(map));
    ok(json!({ "status": "ok", "key": key }), next)
}

#[allow(clippy::too_many_lines)] // validation sequence mirrors Go handler order
fn custom_models_bulk(raw: &Map<String, Value>, payload: &Map<String, Value>) -> WriteOutcome {
    let alias = str_field(payload, "providerAlias")
        .unwrap_or_default()
        .trim()
        .to_string();
    if alias.is_empty() {
        return error(400, "missing providerAlias for a bulk save");
    }
    let kind = str_field(payload, "type")
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("llm")
        .to_string();
    let Some(entries) = payload.get("models").and_then(Value::as_array) else {
        return error(400, "models must be a list of ids or model objects");
    };
    let mut map = custom_map(raw);
    let mut added: Vec<String> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for entry in entries {
        let (id, name, entry_kind, vision, reasoning, context, max_output) = match entry {
            Value::String(id) => (
                id.clone(),
                id.clone(),
                kind.clone(),
                false,
                false,
                0_i64,
                0_i64,
            ),
            Value::Object(obj) => {
                for field in ["contextWindow", "maxOutput"] {
                    if let Some(value) = obj.get(field)
                        && !value.is_null()
                        && !value.is_i64()
                    {
                        return error(400, "invalid JSON");
                    }
                }
                let id = str_field(obj, "id").unwrap_or_default().to_string();
                (
                    id.clone(),
                    str_field(obj, "name")
                        .filter(|n| !n.is_empty())
                        .unwrap_or(&id)
                        .to_string(),
                    str_field(obj, "type")
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .unwrap_or(&kind)
                        .to_string(),
                    obj.get("vision").and_then(Value::as_bool).unwrap_or(false),
                    obj.get("reasoning")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    obj.get("contextWindow")
                        .and_then(Value::as_i64)
                        .unwrap_or_default(),
                    obj.get("maxOutput")
                        .and_then(Value::as_i64)
                        .unwrap_or_default(),
                )
            }
            _ => {
                return error(400, "a model entry must be an id string or a model object");
            }
        };
        let skip = |skipped: &mut Vec<Value>, id: &str, reason: &str, code: &str| {
            skipped.push(json!({ "id": id, "reason": reason, "code": code }));
        };
        if id.trim().is_empty() {
            skip(&mut skipped, &id, "empty id", "EMPTY_ID");
            continue;
        }
        if let Some(reason) = model_id_error(&id) {
            skip(&mut skipped, &id, reason, "INVALID_ID");
            continue;
        }
        if seen.iter().any(|s| s == &id) {
            skip(
                &mut skipped,
                &id,
                "repeated in this batch",
                "DUPLICATE_IN_BATCH",
            );
            continue;
        }
        seen.push(id.clone());
        let key = format!("{alias}|{id}|{entry_kind}");
        if map.contains_key(&key) {
            skip(
                &mut skipped,
                &id,
                "already exists on this provider",
                "ALREADY_EXISTS",
            );
            continue;
        }
        map.insert(
            key,
            json!({
                "providerAlias": alias,
                "id": id,
                "type": entry_kind,
                "name": name,
                "caps": { "vision": vision, "reasoning": reasoning },
                "contextWindow": context,
                "maxOutput": max_output,
            }),
        );
        added.push(id);
    }
    let mut next = raw.clone();
    next.insert("customModels".to_string(), Value::Object(map));
    ok(
        json!({ "status": "ok", "added": added, "skipped": skipped }),
        next,
    )
}

/// `DELETE /api/models/custom/{key}`: no existence check;
/// side effects disable + prune the model when identifiable.
pub fn custom_model_delete(raw: &Map<String, Value>, key: &str) -> WriteOutcome {
    if key.is_empty() {
        return error(400, "missing model key");
    }
    let mut map = custom_map(raw);
    let removed = map.remove(key);
    let (provider, model_id) = {
        let mut parts = key.split('|');
        let first = parts.next().unwrap_or_default();
        match parts.next() {
            Some(second) if !second.is_empty() => (first.to_string(), second.to_string()),
            _ => {
                let row = removed.as_ref().and_then(Value::as_object);
                (
                    row.and_then(|r| str_field(r, "providerAlias"))
                        .unwrap_or_default()
                        .to_string(),
                    row.and_then(|r| str_field(r, "id"))
                        .unwrap_or_default()
                        .to_string(),
                )
            }
        }
    };
    let mut next = raw.clone();
    next.insert("customModels".to_string(), Value::Object(map));
    if !model_id.is_empty() {
        append_disabled(&mut next, &provider, std::slice::from_ref(&model_id));
    }
    ok(json!({ "status": "ok", "key": key }), next)
}

/// `DELETE /api/providers/{id}/models`.
pub fn provider_models_delete(raw: &Map<String, Value>, provider: &str) -> WriteOutcome {
    if provider.is_empty() {
        return error(400, "missing provider");
    }
    let mut map = custom_map(raw);
    let mut removed_keys: Vec<String> = Vec::new();
    let mut removed_ids: Vec<String> = Vec::new();
    let keys: Vec<String> = map.keys().cloned().collect();
    for key in keys {
        let row_alias = map
            .get(&key)
            .and_then(Value::as_object)
            .and_then(|row| str_field(row, "providerAlias"))
            .unwrap_or_default()
            .to_string();
        if (key.split('|').next() == Some(provider) || row_alias == provider)
            && let Some(row) = map.remove(&key)
        {
            let id = row
                .as_object()
                .and_then(|r| str_field(r, "id"))
                .map(str::to_string)
                .or_else(|| key.split('|').nth(1).map(str::to_string))
                .unwrap_or_default();
            if !id.is_empty() {
                removed_ids.push(id);
            }
            removed_keys.push(key);
        }
    }
    removed_keys.sort();
    let mut next = raw.clone();
    next.insert("customModels".to_string(), Value::Object(map));
    let mut removed_aliases: Vec<String> = Vec::new();
    if let Some(aliases) = next.get_mut("modelAliases").and_then(Value::as_object_mut) {
        let prefix = format!("{provider}/");
        let names: Vec<String> = aliases
            .iter()
            .filter(|(_, target)| {
                target.as_str().is_some_and(|t| {
                    let unquoted =
                        serde_json::from_str::<String>(t).unwrap_or_else(|_| t.to_string());
                    unquoted.starts_with(&prefix)
                })
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in names {
            aliases.remove(&name);
            removed_aliases.push(name);
        }
    }
    removed_aliases.sort();
    append_disabled(&mut next, provider, &removed_ids);
    let count = removed_keys.len() + removed_aliases.len();
    ok(
        json!({
            "status": "ok",
            "provider": provider,
            "removedModels": removed_keys,
            "removedAliases": removed_aliases,
            "count": count,
        }),
        next,
    )
}

/// `PUT /api/models/disabled/{provider}`: whole-list replace,
/// no element validation (Go stores the value verbatim).
pub fn disabled_write(raw: &Map<String, Value>, provider: &str, body: &str) -> WriteOutcome {
    if provider.is_empty() {
        return error(400, "missing provider");
    }
    let Some(value) = parse_body(body) else {
        return error(400, "invalid JSON");
    };
    let stored = match &value {
        Value::Array(_) => value.clone(),
        Value::Object(obj) => obj
            .get("models")
            .or_else(|| obj.get("disabledModels"))
            .cloned()
            .unwrap_or_else(|| json!([])),
        _ => json!([]),
    };
    let mut next = raw.clone();
    raw_object_mut(&mut next, "disabledModels").insert(provider.to_string(), stored.clone());
    ok(
        json!({
            "status": "ok",
            "provider": provider,
            "disabledModels": stored,
        }),
        next,
    )
}

/// `POST /api/models/auto-disable`.
pub fn auto_disable_write(raw: &Map<String, Value>, body: &str) -> WriteOutcome {
    let Some(payload) = object_body(body) else {
        return error(400, "invalid JSON");
    };
    if let Some(models) = payload.get("models")
        && !models.is_null()
        && (!models.is_array()
            || models
                .as_array()
                .is_some_and(|items| items.iter().any(|i| !i.is_string())))
    {
        return error(400, "invalid JSON");
    }
    let provider = str_field(&payload, "provider")
        .unwrap_or_default()
        .trim()
        .to_string();
    if provider.is_empty() {
        return error(400, "missing provider");
    }
    let dry_run = payload
        .get("dryRun")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut requested: Vec<String> = payload
        .get("models")
        .and_then(Value::as_array)
        .map_or_default(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty())
                .collect()
        });
    requested.sort();
    requested.dedup();
    let current: Vec<String> = raw_object(raw, "disabledModels")
        .and_then(|buckets| buckets.get(&provider))
        .and_then(Value::as_array)
        .map_or_default(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });
    let mut disabled: Vec<String> = Vec::new();
    let mut already: Vec<String> = Vec::new();
    for id in &requested {
        if current.iter().any(|c| c == id) {
            already.push(id.clone());
        } else {
            disabled.push(id.clone());
        }
    }
    let body = json!({
        "provider": provider,
        "disabled": disabled,
        "alreadyDisabled": already,
        "total": requested.len(),
        "dryRun": dry_run,
    });
    if dry_run || disabled.is_empty() {
        return ok_no_write(body);
    }
    let mut merged = current;
    merged.extend(disabled);
    merged.sort();
    let mut next = raw.clone();
    raw_object_mut(&mut next, "disabledModels").insert(provider, json!(merged));
    ok(body, next)
}

/// `PUT /api/models/health`: merge known typed fields into
/// the canonical config, preserving audit/failures siblings.
pub fn health_write(raw: &Map<String, Value>, body: &str) -> WriteOutcome {
    let Some(payload) = parse_body(body) else {
        return error(400, "invalid JSON");
    };
    let Some(payload) = payload.as_object() else {
        return error(400, "modelHealth must be an object");
    };
    if let Some(scope) = payload.get("scope").and_then(Value::as_str) {
        let scope = scope.trim();
        if !scope.is_empty() && !matches!(scope, "history" | "failed") {
            return error(400, "scope must be \"history\" or \"failed\"");
        }
    }
    let mut next = raw.clone();
    let stored = raw_object_mut(&mut next, "modelHealth");
    for key in ["enabled", "autoEnable"] {
        if let Some(value) = payload.get(key).and_then(Value::as_bool) {
            stored.insert(key.to_string(), json!(value));
        }
    }
    for key in ["intervalMin", "threshold"] {
        if let Some(value) = payload.get(key).and_then(Value::as_f64) {
            #[allow(clippy::cast_possible_truncation)]
            let value = value as i64;
            stored.insert(key.to_string(), json!(value));
        }
    }
    if let Some(scope) = payload.get("scope").and_then(Value::as_str) {
        let scope = scope.trim();
        stored.insert(
            "scope".to_string(),
            json!(if scope.is_empty() { "history" } else { scope }),
        );
    }
    // Go stores only the canonical five fields; audit and
    // failures live in their own stores there.
    if let Some(stored) = next.get_mut("modelHealth").and_then(Value::as_object_mut) {
        stored.remove("audit");
        stored.remove("failures");
    }
    // Canonicalize in place with Go defaults/clamps.
    let canonical = crate::dashboard_models::health_view(&next);
    let config = canonical
        .get("config")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Some(config_map) = config.as_object() {
        let stored = raw_object_mut(&mut next, "modelHealth");
        for (key, value) in config_map {
            stored.insert(key.clone(), value.clone());
        }
    }
    ok(json!({ "status": "ok", "config": config }), next)
}

/// `PUT /api/models/alias`.
pub fn alias_write(raw: &Map<String, Value>, body: &str) -> WriteOutcome {
    let Some(payload) = object_body(body) else {
        return error(400, "invalid JSON");
    };
    for key in ["model", "alias"] {
        if let Some(value) = payload.get(key)
            && !value.is_null()
            && !value.is_string()
        {
            return error(400, "invalid JSON");
        }
    }
    let model = str_field(&payload, "model").unwrap_or_default();
    let alias = str_field(&payload, "alias").unwrap_or_default();
    if model.is_empty() || alias.is_empty() {
        return error(400, "model and alias required");
    }
    if let Some(conflict) = combo_name_conflict(raw, alias) {
        return conflict;
    }
    let mut next = raw.clone();
    raw_object_mut(&mut next, "modelAliases").insert(
        alias.to_string(),
        json!(serde_json::to_string(model).unwrap_or_default()),
    );
    ok(
        json!({ "success": true, "model": model, "alias": alias }),
        next,
    )
}

/// `DELETE /api/models/alias?alias=`.
pub fn alias_delete(raw: &Map<String, Value>, alias: Option<&str>) -> WriteOutcome {
    let Some(alias) = alias.filter(|a| !a.is_empty()) else {
        return error(400, "alias required");
    };
    let mut next = raw.clone();
    if let Some(aliases) = next.get_mut("modelAliases").and_then(Value::as_object_mut) {
        aliases.remove(alias);
    }
    ok(json!({ "success": true }), next)
}

// ---------- cache / breakers / console ----------

/// `DELETE /api/cache`: no semantic cache here, so counts
/// are Go's unconfigured-cache answers; validation matches.
pub fn cache_delete(
    model: Option<&str>,
    signature: Option<&str>,
    stale_ms: Option<&str>,
) -> WriteOutcome {
    if model.is_some_and(|m| !m.is_empty()) {
        return ok_no_write(json!({ "success": true, "count": 0 }));
    }
    if signature.is_some_and(|s| !s.is_empty()) {
        return ok_no_write(json!({ "success": false }));
    }
    if let Some(stale) = stale_ms {
        match stale.parse::<i64>() {
            Ok(value) if value > 0 => {
                return ok_no_write(json!({ "success": true, "count": 0 }));
            }
            _ => {
                return error(400, "staleMs must be a positive integer (milliseconds)");
            }
        }
    }
    ok_no_write(json!({ "success": true }))
}

/// `DELETE /api/cache/entries?id=|signature=`.
pub fn cache_entry_delete(id: Option<&str>, signature: Option<&str>) -> WriteOutcome {
    let present = id
        .filter(|v| !v.is_empty())
        .or_else(|| signature.filter(|v| !v.is_empty()));
    if present.is_none() {
        return error(400, "missing entry id");
    }
    ok_no_write(json!({ "success": false }))
}

/// Breaker reset validation (`POST /api/model-breakers/...`).
pub fn breaker_reset(provider: &str, model: &str) -> WriteOutcome {
    if provider.is_empty() || model.is_empty() {
        return error(400, "provider and model are required");
    }
    ok_no_write(json!({ "status": "ok" }))
}

/// `PUT /api/translator/console-logs/level`.
pub fn console_level_write(body: &str) -> WriteOutcome {
    let level = object_body(body)
        .and_then(|map| {
            map.get("level")
                .and_then(Value::as_str)
                .map(|l| l.trim().to_ascii_lowercase())
        })
        .filter(|l| !l.is_empty());
    let Some(level) = level else {
        return error(400, "missing log level");
    };
    if !matches!(level.as_str(), "debug" | "info" | "warn" | "error") {
        return error(400, "invalid log level (debug, info, warn, error)");
    }
    ok_no_write(json!({ "success": true, "level": level }))
}

// ---------- playground / restart validation ----------

/// Playground payload validation + chat-body rebuild (Go
/// `playground.go`): returns the `/v1/chat/completions` body
/// to forward, or the error outcome. `key_id` non-empty is
/// refused: keys are undecided, so no key can resolve.
#[allow(clippy::result_large_err)] // outcome is the error body
pub fn playground_body(body: &str) -> Result<Value, WriteOutcome> {
    if body.len() > 4 * 1024 * 1024 {
        return Err(error(400, "invalid JSON"));
    }
    let Some(payload) = object_body(body) else {
        return Err(error(400, "invalid JSON"));
    };
    for key in ["model", "keyId"] {
        if let Some(value) = payload.get(key)
            && !value.is_null()
            && !value.is_string()
        {
            return Err(error(400, "invalid JSON"));
        }
    }
    if let Some(messages) = payload.get("messages")
        && !messages.is_null()
        && !messages.is_array()
    {
        return Err(error(400, "invalid JSON"));
    }
    if let Some(max_tokens) = payload.get("maxTokens")
        && !max_tokens.is_null()
        && !max_tokens.is_i64()
    {
        return Err(error(400, "invalid JSON"));
    }
    if let Some(stream) = payload.get("stream")
        && !stream.is_null()
        && !stream.is_boolean()
    {
        return Err(error(400, "invalid JSON"));
    }
    let model = str_field(&payload, "model").unwrap_or_default();
    let messages = payload
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if model.is_empty() || messages.is_empty() {
        return Err(error(400, "model and messages are required"));
    }
    if str_field(&payload, "keyId").is_some_and(|k| !k.is_empty()) {
        return Err(error(400, "unknown or inactive key"));
    }
    let mut chat = Map::new();
    chat.insert("model".to_string(), json!(model));
    chat.insert("messages".to_string(), Value::Array(messages));
    chat.insert(
        "stream".to_string(),
        json!(
            payload
                .get("stream")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        ),
    );
    if let Some(max_tokens) = payload.get("maxTokens").filter(|v| !v.is_null()) {
        chat.insert("max_tokens".to_string(), max_tokens.clone());
    }
    if let Some(temperature) = payload.get("temperature").filter(|v| !v.is_null()) {
        chat.insert("temperature".to_string(), temperature.clone());
    }
    Ok(Value::Object(chat))
}

/// Restart request validation (Go `system_restart.go`):
/// JSON content type, <=1KiB, exactly `{"confirm":"restart"}`.
pub fn restart_validate(content_type: Option<&str>, body: &str) -> Option<WriteOutcome> {
    let is_json = content_type.is_some_and(|ct| {
        ct.split(';')
            .next()
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
    });
    if !is_json {
        return Some(error(415, "application/json body required"));
    }
    if body.len() > 1024 {
        return Some(error(
            400,
            "send {\"confirm\":\"restart\"} to restart the gateway",
        ));
    }
    let mut stream = serde_json::Deserializer::from_str(body).into_iter::<Value>();
    let first = stream.next();
    let Some(Ok(value)) = first else {
        return Some(error(
            400,
            "send {\"confirm\":\"restart\"} to restart the gateway",
        ));
    };
    if stream.next().is_some() {
        return Some(error(400, "unexpected trailing data"));
    }
    let confirmed = value.as_object().is_some_and(|map| {
        map.len() == 1 && map.get("confirm").and_then(Value::as_str) == Some("restart")
    });
    if !confirmed {
        return Some(error(
            400,
            "send {\"confirm\":\"restart\"} to restart the gateway",
        ));
    }
    None
}

// ---------- recording dispatcher ----------

/// Recursively sort object keys (Go map marshaling order),
/// so recorded cases compare byte-exact.
pub(crate) fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|key| (key.clone(), canonical(&map[key])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// One recorded write case as JSON in/out, the shape the
/// rust-anything bridge replays: input
/// `{op, raw, body, id, provider, key, query, candidates}`,
/// output `{status, body, raw}` where `raw` is the resulting
/// config map (unchanged input when the write persisted
/// nothing). Settings success bodies are the placeholder
/// here; the handler substitutes the sanitized view.
#[must_use]
#[allow(clippy::too_many_lines)] // op dispatch table
pub fn apply_write_json(input: &str) -> String {
    let parsed: Value = match serde_json::from_str(input) {
        Ok(value @ Value::Object(_)) => value,
        _ => {
            return canonical(&json!({
                "status": 400,
                "body": { "error": "bad input" },
                "raw": {},
            }))
            .to_string();
        }
    };
    let op = parsed.get("op").and_then(Value::as_str).unwrap_or_default();
    let raw: Map<String, Value> = parsed
        .get("raw")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let body = parsed
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let id = parsed.get("id").and_then(Value::as_str).unwrap_or_default();
    let provider = parsed
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let key = parsed
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let query = |name: &str| {
        parsed
            .get("query")
            .and_then(Value::as_object)
            .and_then(|q| q.get(name))
            .and_then(Value::as_str)
    };
    let candidates: Vec<String> = parsed
        .get("candidates")
        .and_then(Value::as_array)
        .map_or_default(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });
    let outcome = match op {
        "settings" => settings_write(&raw, body),
        "combo_create" => combo_create(&raw, body),
        "combo_update" => combo_update(&raw, id, body),
        "combo_delete" => combo_delete(&raw, id),
        "combo_preview" => combo_smart(&raw, id, body, &candidates, false),
        "combo_load" => combo_smart(&raw, id, body, &candidates, true),
        "combo_reconcile" => combo_reconcile(&raw, query("id"), &candidates),
        "custom_write" => custom_model_write(&raw, body),
        "custom_delete" => custom_model_delete(&raw, key),
        "provider_models_delete" => provider_models_delete(&raw, provider),
        "disabled_write" => disabled_write(&raw, provider, body),
        "auto_disable" => auto_disable_write(&raw, body),
        "health_write" => health_write(&raw, body),
        "alias_write" => alias_write(&raw, body),
        "alias_delete" => alias_delete(&raw, query("alias")),
        "cache_delete" => cache_delete(query("model"), query("signature"), query("staleMs")),
        "cache_entry_delete" => cache_entry_delete(query("id"), query("signature")),
        "breaker_reset" => breaker_reset(provider, id),
        "breaker_reset_all" => ok_no_write(json!({ "status": "ok" })),
        "console_level" => console_level_write(body),
        "playground" => match playground_body(body) {
            Ok(chat) => ok_no_write(json!({ "chat": chat })),
            Err(outcome) => outcome,
        },
        "restart" => restart_validate(query("contentType"), body)
            .unwrap_or_else(|| ok_no_write(json!({ "success": true, "restarting": true }))),
        _ => crate::dashboard_stub::apply_stub_op(
            op,
            &raw,
            body,
            id,
            provider,
            key,
            &|name: &str| query(name).map(str::to_string),
            parsed.get("nowMs").and_then(Value::as_i64).unwrap_or(0),
        )
        .unwrap_or(WriteOutcome {
            status: 400,
            body: json!({ "error": "bad input" }),
            raw: Some(Map::new()),
        }),
    };
    let mut final_raw = outcome.raw.unwrap_or(raw);
    if op.starts_with("combo_")
        && let Some(strategies) = final_raw
            .get_mut("comboStrategies")
            .and_then(Value::as_object_mut)
    {
        strategies.retain(|_, entry| {
            entry
                .as_object()
                .and_then(|entry| entry.get("strategy"))
                .and_then(Value::as_str)
                .is_some_and(|strategy| !strategy.is_empty() && strategy != "fallback")
        });
        for entry in strategies.values_mut().filter_map(Value::as_object_mut) {
            if let Some(strategy) = entry.get("strategy").cloned() {
                entry.insert("fallbackStrategy".to_string(), strategy);
            }
        }
    }
    if final_raw
        .get("comboStrategies")
        .and_then(Value::as_object)
        .is_some_and(Map::is_empty)
    {
        final_raw.remove("comboStrategies");
    }
    canonical(&json!({
        "status": outcome.status,
        "body": outcome.body,
        "raw": final_raw,
    }))
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(text: &str) -> Map<String, Value> {
        serde_json::from_str(text).expect("raw map")
    }

    #[test]
    fn settings_merge_and_guards() {
        let base = raw(r#"{"theme":"dark","kiloApiKey":"synthetic"}"#);
        let out = settings_write(&base, r#"{"theme":"light","defaultRpm":60}"#);
        assert_eq!(out.status, 200);
        let next = out.raw.expect("persisted");
        assert_eq!(next["theme"], json!("light"));
        assert_eq!(next["kiloApiKey"], json!("synthetic"));
        assert_eq!(settings_write(&base, r#"{"password":"x"}"#).status, 400);
        assert_eq!(
            settings_write(&base, r#"{"defaultRpm":"fast"}"#).body["error"]["message"],
            json!("setting defaultRpm must be a number")
        );
        let toggle = settings_write(&base, r#"{"rtkEnabled":true,"rtkIntensity":"aggressive"}"#);
        assert_eq!(
            toggle.raw.expect("persisted")["plugins"]["rtk"],
            json!({ "enabled": true, "level": "ultra" })
        );
        // Written fields drop their stale flat twins (else
        // persist's canonical-wins expansion shadows the new
        // nested value); untouched fields keep theirs.
        let stale =
            raw(r#"{"cavemanEnabled":true,"CavemanLevel":"wenyan-ultra","ponytailLevel":"lite"}"#);
        let out = settings_write(&stale, r#"{"cavemanLevel":"full"}"#);
        let next = out.raw.expect("persisted");
        assert_eq!(next["plugins"]["caveman"]["level"], json!("full"));
        assert!(next.get("CavemanLevel").is_none());
        assert_eq!(next["cavemanEnabled"], json!(true));
        assert_eq!(next["ponytailLevel"], json!("lite"));
    }

    #[test]
    fn combo_crud_and_smart() {
        let base = raw("{}");
        let created = combo_create(
            &base,
            r#"{"name":"fast","models":["big-pickle","kilo-auto/free"],"strategy":"round-robin"}"#,
        );
        assert_eq!(created.body, json!({ "status": "ok", "id": "fast" }));
        let state = created.raw.expect("persisted");
        assert_eq!(
            state["comboStrategies"]["fast"]["strategy"],
            json!("round-robin")
        );
        let updated = combo_update(&state, "fast", r#"{"models":["big-pickle"]}"#);
        let state = updated.raw.expect("persisted");
        assert_eq!(state["combos"][0]["models"], json!(["big-pickle"]));
        let preview = combo_smart(
            &state,
            "fast",
            r#"{"matchRules":[{"pattern":"*free*"}]}"#,
            &["big-pickle".to_string(), "kilo-auto/free".to_string()],
            false,
        );
        assert_eq!(preview.body["added"], json!(["kilo-auto/free"]));
        let deleted = combo_delete(&state, "fast");
        assert_eq!(deleted.raw.expect("persisted")["combos"], json!([]));
        assert_eq!(combo_update(&state, "nope", "{}").status, 404);
    }

    #[test]
    fn models_writes_round_trip() {
        let base = raw("{}");
        let custom = custom_model_write(
            &base,
            r#"{"providerAlias":"oc","id":"my-model","value":{"providerAlias":"oc","id":"my-model","name":"Mine"}}"#,
        );
        assert_eq!(custom.body["key"], json!("oc|my-model|llm"));
        let state = custom.raw.expect("persisted");
        let disabled = disabled_write(&state, "oc", r#"["a","b"]"#);
        let state = disabled.raw.expect("persisted");
        assert_eq!(state["disabledModels"]["oc"], json!(["a", "b"]));
        let auto = auto_disable_write(
            &state,
            r#"{"provider":"oc","models":["b","c"],"dryRun":false}"#,
        );
        assert_eq!(auto.body["disabled"], json!(["c"]));
        let alias = alias_write(&state, r#"{"model":"oc/big-pickle","alias":"bp"}"#);
        let state = alias.raw.expect("persisted");
        assert_eq!(state["modelAliases"]["bp"], json!("\"oc/big-pickle\""));
        let health = health_write(&state, r#"{"enabled":true,"threshold":500}"#);
        assert_eq!(health.body["config"]["threshold"], json!(100));
    }

    #[test]
    fn misc_validation() {
        assert_eq!(cache_delete(None, None, Some("0")).status, 400);
        assert_eq!(cache_entry_delete(None, None).status, 400);
        assert_eq!(
            console_level_write(r#"{"level":"DEBUG"}"#).body["level"],
            json!("debug")
        );
        assert!(restart_validate(Some("application/json"), r#"{"confirm":"restart"}"#).is_none());
        assert_eq!(
            restart_validate(Some("text/plain"), "{}")
                .expect("415")
                .status,
            415
        );
        let chat = playground_body(
            r#"{"model":"big-pickle","messages":[{"role":"user","content":"hi"}],"maxTokens":8,"stream":true}"#,
        )
        .expect("chat body");
        assert_eq!(chat["max_tokens"], json!(8));
    }
}
