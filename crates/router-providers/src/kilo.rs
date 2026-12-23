//! Kilo Code free lane: catalog classification, config, headers, pace.
//!
//! Ported from bansos-router-go `internal/upstreams` (`IsFreeKiloModel`,
//! `IsChatKiloModel`, `KiloModel`, `kiloUpstream.FetchCatalog` /
//! `headers` / `Pace`, `newKiloUpstream`) under rust-anything:
//! recorded through exported wrappers in a throwaway bansos copy
//! (`porting/README.md`). Transform is identity and there is no retry
//! shape, as recorded. Env names here are our own
//! (`ROUTER_KILO_API_KEY` / `ROUTER_KILO_MODELS` /
//! `ROUTER_KILO_FREE_PACE_MS`); the recorded resolution semantics take
//! the env values as inputs.

use std::collections::BTreeMap;

use router_translator::value::{Value, js_number, js_opt_prop, js_prop, js_truthy};

use crate::zen_catalog::{ModelDef, make_model_def, member, num_value};

/// Kilo gateway chat endpoint. Upstream kilocode @`c1579ec`
/// `packages/kilo-gateway/src/api/constants.ts:19,37` defaults to
/// `https://ai-gateway.kilo.ai/api/v1`; the bansos-era
/// `api.kilo.ai/api/gateway/*` surface is legacy/undocumented.
pub const KILO_CHAT_URL: &str = "https://ai-gateway.kilo.ai/api/v1/chat/completions";
/// Kilo gateway model listing (`{base}/models`, models.ts:241).
pub const KILO_CATALOG_URL: &str = "https://ai-gateway.kilo.ai/api/v1/models";

fn includes_str(value: &Value, want: &str) -> Result<bool, String> {
    match value {
        Value::Array(items) => Ok(items.iter().any(|item| item.as_str() == Some(want))),
        Value::String(s) => Ok(s.contains(want)),
        _ => Err("TypeError: includes is not a function".to_string()),
    }
}

/// Is this Kilo listing entry free? Upstream kilocode @`c1579ec`
/// anonymous selection is `isFree === true` or `kilo-auto/free`
/// (`packages/opencode/src/provider/provider.ts:1200,2411`); an
/// explicit `isFree` boolean decides. Absent that, the bansos
/// fallback stands: zero prompt+completion pricing, or (pricing
/// absent/unparseable) the `:free` id suffix.
///
/// # Errors
/// The recorded `TypeError`s when `model` is nullish or its `id` is
/// not a string on the suffix path.
pub fn kilo_is_free(model: &Value) -> Result<bool, String> {
    if let Some(Value::Bool(is_free)) = model.get("isFree") {
        return Ok(*is_free || j_string(model, "id") == "kilo-auto/free");
    }
    if j_string(model, "id") == "kilo-auto/free" {
        return Ok(true);
    }
    let pricing = js_prop(model, "pricing")?;
    let prompt = js_number(&js_opt_prop(&pricing, "prompt"));
    let completion = js_number(&js_opt_prop(&pricing, "completion"));
    if !prompt.is_finite() || !completion.is_finite() {
        let id = js_prop(model, "id")?;
        let Some(id) = id.as_str() else {
            return Err("TypeError: m.id.endsWith is not a function".to_string());
        };
        return Ok(id.ends_with(":free"));
    }
    #[allow(clippy::float_cmp)] // recorded exact zero comparison
    Ok(prompt == 0.0 && completion == 0.0)
}

/// Is this a chat model? Missing/non-array output modalities count as
/// chat; otherwise exactly `["text"]`.
///
/// # Errors
/// The recorded `TypeError` when `model` is nullish.
pub fn kilo_is_chat(model: &Value) -> Result<bool, String> {
    let arch = js_prop(model, "architecture")?;
    let out = js_opt_prop(&arch, "output_modalities");
    let Value::Array(items) = &out else {
        return Ok(true);
    };
    if items.len() != 1 {
        return Ok(false);
    }
    Ok(items[0].as_str() == Some("text"))
}

/// Build the model definition for a Kilo listing entry.
///
/// # Errors
/// The recorded `TypeError`s when `model` is nullish or
/// `input_modalities` / `supported_parameters` have no `includes`.
pub fn kilo_model(model: &Value, paid: Option<bool>) -> Result<Value, String> {
    let arch = js_prop(model, "architecture")?;
    let mut modalities = js_opt_prop(&arch, "input_modalities");
    if modalities.is_nullish() {
        modalities = Value::Array(Vec::new());
    }
    let has_image = includes_str(&modalities, "image")?;
    let input = if has_image {
        Value::Array(vec![Value::from("text"), Value::from("image")])
    } else {
        Value::Array(vec![Value::from("text")])
    };
    let mut ctx_val = js_prop(model, "context_length")?;
    if ctx_val.is_nullish() {
        ctx_val = js_opt_prop(&js_opt_prop(model, "top_provider"), "context_length");
    }
    if ctx_val.is_nullish() {
        ctx_val = Value::from(0i64);
    }
    let context = js_number(&ctx_val);
    let mut out_val = js_opt_prop(&js_opt_prop(model, "top_provider"), "max_completion_tokens");
    if out_val.is_nullish() {
        out_val = Value::from(0i64);
    }
    let output = js_number(&out_val);
    let params = js_opt_prop(model, "supported_parameters");
    let id = js_opt_prop(model, "id");
    let mut name = js_opt_prop(model, "name");
    if !js_truthy(&name) {
        name = id.clone();
    }
    let reasoning = if params.is_nullish() {
        false
    } else {
        includes_str(&params, "reasoning")?
    };
    let context_window = if context > 0.0 { context } else { 200_000.0 };
    let max_tokens = if output > 0.0 { output } else { 32_768.0 };
    let mut partial = Value::Object(vec![
        member("id", id),
        member("name", name),
        member("source", Value::from("kilo")),
        member("reasoning", Value::Bool(reasoning)),
        member("contextWindow", num_value(context_window)),
        member("maxTokens", num_value(max_tokens)),
        member("input", input),
        member(
            "compat",
            Value::Object(vec![
                member("supportsReasoningEffort", Value::Bool(false)),
                member("supportsDeveloperRole", Value::Bool(false)),
            ]),
        ),
    ]);
    if paid == Some(true) {
        partial = partial.with("paid", Value::Bool(true));
    }
    if js_truthy(&params) {
        let tools = includes_str(&params, "tools")?;
        partial = partial.with("supportsTools", Value::Bool(tools));
    }
    Ok(make_model_def(&partial))
}

fn j_string<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).map_or("", Value::text_or_empty)
}

/// Classify a fetched Kilo listing (`FetchCatalog`'s pure loop):
/// chat + free entries, `:free`-twin dedupe, extra ids (paid listed
/// extras gated `paid`, dropped `:free`/`/free` promos offered).
/// `None` is the recorded ok=false (non-2xx, malformed, nothing kept).
#[must_use]
pub fn kilo_classify_catalog(
    status: i64,
    body: &str,
    extra_ids: &[String],
) -> Option<Vec<ModelDef>> {
    if !(200..=299).contains(&status) {
        return None;
    }
    let listing = Value::parse(body).ok()?;
    let data = js_opt_prop(&listing, "data");
    let entries: Vec<Value> = match &data {
        Value::Array(items) => items.clone(),
        _ => Vec::new(),
    };
    let live: Vec<Value> = entries
        .into_iter()
        .filter(|m| !j_string(m, "id").is_empty())
        .filter(|m| kilo_is_chat(m).unwrap_or(false))
        .collect();
    let free: Vec<Value> = live
        .iter()
        .filter(|m| kilo_is_free(m).unwrap_or(false))
        .cloned()
        .collect();
    let twins: Vec<String> = free
        .iter()
        .filter_map(|m| j_string(m, "id").strip_suffix(":free").map(str::to_string))
        .collect();
    let mut models: Vec<ModelDef> = Vec::new();
    for m in &free {
        let id = j_string(m, "id");
        if !id.ends_with(":free") && twins.iter().any(|t| t == id) {
            continue;
        }
        if let Ok(def) = kilo_model(m, None) {
            models.push(ModelDef::from_value(&def));
        }
    }
    for id in extra_ids {
        if models.iter().any(|m| &m.id == id) {
            continue;
        }
        if let Some(listed) = live.iter().find(|m| j_string(m, "id") == id) {
            let paid = !kilo_is_free(listed).unwrap_or(false);
            if let Ok(def) = kilo_model(listed, Some(paid)) {
                models.push(ModelDef::from_value(&def));
            }
        } else if id.ends_with(":free") || id.ends_with("/free") {
            let entry = Value::Object(vec![member("id", Value::from(id.as_str()))]);
            if let Ok(def) = kilo_model(&entry, None) {
                models.push(ModelDef::from_value(&def));
            }
        }
    }
    if models.is_empty() {
        return None;
    }
    Some(models)
}

/// Resolved Kilo lane configuration.
#[derive(Debug, Clone)]
pub struct KiloConfig {
    /// API key; empty means signed-out (`Bearer anonymous`).
    pub api_key: String,
    /// Extra model ids, deduped in insertion order.
    pub extra_ids: Vec<String>,
    /// Free-model pace in ms; `NaN`/non-positive disables pacing.
    pub pace_ms: f64,
}

impl KiloConfig {
    /// Resolve from explicit values + env values, as recorded:
    /// explicit key wins, then env; explicit models win, then the
    /// comma-separated env list; pace defaults 3000, unparsable env
    /// is `NaN` (pacing disabled).
    #[must_use]
    pub fn resolve(
        api_key: &str,
        models: &[String],
        env_api_key: Option<&str>,
        env_models: Option<&str>,
        env_pace_ms: Option<&str>,
    ) -> KiloConfig {
        let api_key = api_key.trim();
        let api_key = if api_key.is_empty() {
            env_api_key.unwrap_or_default().trim().to_string()
        } else {
            api_key.to_string()
        };
        let extra: Vec<String> = if models.is_empty() {
            env_models
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        } else {
            models.to_vec()
        };
        let mut extra_ids: Vec<String> = Vec::new();
        for id in extra {
            if !extra_ids.contains(&id) {
                extra_ids.push(id);
            }
        }
        let pace_ms = match env_pace_ms {
            None => 3000.0,
            Some(raw) => raw.trim().parse::<f64>().unwrap_or(f64::NAN),
        };
        KiloConfig {
            api_key,
            extra_ids,
            pace_ms,
        }
    }

    /// Resolve from our env names (`ROUTER_KILO_*`).
    #[must_use]
    pub fn from_env() -> KiloConfig {
        let get = |key: &str| std::env::var(key).ok();
        KiloConfig::resolve(
            "",
            &[],
            get("ROUTER_KILO_API_KEY").as_deref(),
            get("ROUTER_KILO_MODELS").as_deref(),
            get("ROUTER_KILO_FREE_PACE_MS").as_deref(),
        )
    }

    /// Chat headers, upstream kilocode @`c1579ec` shape: signed-out
    /// chat sends `Bearer anonymous` (constants.ts:89, loader.ts:21;
    /// gateway rate-limits free models per IP), editor/mode/referer/
    /// title from headers.ts:45-92 + request.ts:260. No version is
    /// invented: editor is plain `Kilo CLI`.
    #[must_use]
    pub fn headers(&self) -> BTreeMap<String, String> {
        self.headers_with_identity("", "")
    }

    /// Chat headers plus stable task/machine identity
    /// (`X-KILOCODE-TASKID` = session id, request.ts:263;
    /// `X-KILOCODE-MACHINEID` persisted UUID, identity.ts:32).
    /// Task id is stable per conversation and never rotated on 429:
    /// the anonymous limit is per IP, rotation cannot help.
    #[must_use]
    pub fn headers_with_identity(
        &self,
        task_id: &str,
        machine_id: &str,
    ) -> BTreeMap<String, String> {
        let key = if self.api_key.is_empty() {
            "anonymous"
        } else {
            &self.api_key
        };
        let mut headers = BTreeMap::from([
            ("authorization".to_string(), format!("Bearer {key}")),
            (
                "user-agent".to_string(),
                "opencode-kilo-provider".to_string(),
            ),
            ("x-kilocode-editorname".to_string(), "Kilo CLI".to_string()),
            ("x-kilocode-mode".to_string(), "code".to_string()),
            (
                "http-referer".to_string(),
                "https://kilocode.ai".to_string(),
            ),
            ("x-title".to_string(), "Kilo Code".to_string()),
        ]);
        if !task_id.is_empty() {
            headers.insert("x-kilocode-taskid".to_string(), task_id.to_string());
        }
        if !machine_id.is_empty() {
            headers.insert("x-kilocode-machineid".to_string(), machine_id.to_string());
        }
        headers
    }

    /// Catalog headers: upstream omits Authorization when no token
    /// (models.ts:248); a real key is sent when configured.
    #[must_use]
    pub fn catalog_headers(&self) -> BTreeMap<String, String> {
        let mut headers = self.headers();
        if self.api_key.is_empty() {
            headers.remove("authorization");
        }
        headers
    }
}

/// Stable Kilo task/machine identity, persisted once in the data
/// dir (`kilo-identity.json`, 0600) and reused across restarts.
/// Never rotated: anonymous free quota is per IP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KiloIdentity {
    pub task_id: String,
    pub machine_id: String,
}

fn kilo_uuid() -> String {
    let mut bytes = [0u8; 16];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        use std::io::Read as _;
        let _ = file.read_exact(&mut bytes);
    }
    if bytes.iter().all(|b| *b == 0) {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0u128, |d| d.as_nanos())
            ^ u128::from(std::process::id());
        let seed_bytes = seed.to_le_bytes();
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = seed_bytes[i % 16] ^ u8::try_from(i).unwrap_or(0).wrapping_mul(0x9e);
        }
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

impl KiloIdentity {
    /// Load the persisted identity from `dir`, minting and saving
    /// (0600 on unix) on first use. Corrupt/missing file re-mints.
    #[must_use]
    pub fn load_or_create(dir: &std::path::Path) -> KiloIdentity {
        let file = dir.join("kilo-identity.json");
        if let Ok(text) = std::fs::read_to_string(&file)
            && let Ok(value) = Value::parse(&text)
        {
            let task_id = j_string(&value, "taskId").to_string();
            let machine_id = j_string(&value, "machineId").to_string();
            if !task_id.is_empty() && !machine_id.is_empty() {
                return KiloIdentity {
                    task_id,
                    machine_id,
                };
            }
        }
        let identity = KiloIdentity {
            task_id: kilo_uuid(),
            machine_id: kilo_uuid(),
        };
        let _ = std::fs::create_dir_all(dir);
        let body = format!(
            "{{\"taskId\":\"{}\",\"machineId\":\"{}\"}}\n",
            identity.task_id, identity.machine_id
        );
        if std::fs::write(&file, body).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
            }
        }
        identity
    }
}

/// Free-model pacing state: starts of free (non-paid) models are
/// queued `pace_ms` apart — one shared per-IP allowance upstream
/// (usage-and-billing.md:82), so `isFree` models without a `:free`
/// suffix pace too. Paid models are not paced. The caller holds
/// the pacer across the
/// wait, which is the queue.
#[derive(Debug)]
pub struct KiloPacer {
    pace_ms: f64,
    last_free_start_ms: Option<i64>,
}

impl KiloPacer {
    #[must_use]
    pub fn new(pace_ms: f64) -> KiloPacer {
        KiloPacer {
            pace_ms,
            last_free_start_ms: None,
        }
    }

    /// Milliseconds to wait before starting `model` at `now_ms`
    /// (0 = immediate), recording the start when the wait elapses:
    /// call [`KiloPacer::mark_start`] after sleeping.
    #[must_use]
    pub fn wait_ms(&self, model: &ModelDef, now_ms: i64) -> i64 {
        #[allow(clippy::neg_cmp_op_on_partial_ord)] // Go `!(paceMs > 0)`: NaN disables pacing
        if !(self.pace_ms > 0.0) || model.paid {
            return 0;
        }
        let Some(last) = self.last_free_start_ms else {
            return 0;
        };
        #[allow(clippy::cast_possible_truncation)] // Go time.Duration(paceMs)*ms truncates
        let pace = self.pace_ms as i64;
        last.saturating_add(pace).saturating_sub(now_ms).max(0)
    }

    /// Record a free-model start (only paced models move the clock).
    pub fn mark_start(&mut self, model: &ModelDef, now_ms: i64) {
        if self.pace_ms > 0.0 && !model.paid {
            self.last_free_start_ms = Some(now_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_and_chat_and_model() {
        let m = Value::parse(
            r#"{"id":"a/model:free","name":"A","context_length":1000,"architecture":{"input_modalities":["text","image"],"output_modalities":["text"]},"supported_parameters":["reasoning","tools"],"pricing":{"prompt":"0","completion":"0"}}"#,
        )
        .expect("parse");
        assert!(kilo_is_free(&m).expect("free"));
        assert!(kilo_is_chat(&m).expect("chat"));
        let def = ModelDef::from_value(&kilo_model(&m, None).expect("model"));
        assert_eq!(def.source, "kilo");
        assert_eq!(def.context_window, 1000);
        assert_eq!(def.input, ["text", "image"]);
        assert_eq!(def.supports_tools, Some(true));
    }

    #[test]
    fn catalog_twin_dedupe_and_extras() {
        let body = r#"{"data":[
            {"id":"a/model:free","pricing":{"prompt":"0","completion":"0"}},
            {"id":"a/model","pricing":{"prompt":"0","completion":"0"}},
            {"id":"b/paid","pricing":{"prompt":"0.1","completion":"0.2"}}
        ]}"#;
        let extra = vec!["b/paid".to_string(), "d/promo:free".to_string()];
        let models = kilo_classify_catalog(200, body, &extra).expect("catalog");
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["a/model:free", "b/paid", "d/promo:free"]);
        assert!(models[1].paid);
        assert!(kilo_classify_catalog(404, body, &[]).is_none());
    }

    #[test]
    fn is_free_upstream_field_and_headers() {
        // isFree decides when present, even with nonzero pricing.
        let m = Value::parse(
            r#"{"id":"a/model","isFree":true,"pricing":{"prompt":"0.1","completion":"0.2"}}"#,
        )
        .expect("parse");
        assert!(kilo_is_free(&m).expect("free"));
        let paid = Value::parse(
            r#"{"id":"a/model","isFree":false,"pricing":{"prompt":"0","completion":"0"}}"#,
        )
        .expect("parse");
        assert!(!kilo_is_free(&paid).expect("paid"));
        let auto = Value::parse(r#"{"id":"kilo-auto/free"}"#).expect("parse");
        assert!(kilo_is_free(&auto).expect("auto free"));
        // Chat: Bearer anonymous + editor/mode/task/machine.
        let cfg = KiloConfig::resolve("", &[], None, None, None);
        let headers = cfg.headers_with_identity("task-1", "machine-1");
        assert_eq!(headers["authorization"], "Bearer anonymous");
        assert_eq!(headers["x-kilocode-editorname"], "Kilo CLI");
        assert_eq!(headers["x-kilocode-mode"], "code");
        assert_eq!(headers["x-kilocode-taskid"], "task-1");
        assert_eq!(headers["x-kilocode-machineid"], "machine-1");
        // Catalog: no Authorization signed-out; key sent when set.
        assert!(!cfg.catalog_headers().contains_key("authorization"));
        let keyed = KiloConfig::resolve("k", &[], None, None, None);
        assert_eq!(keyed.catalog_headers()["authorization"], "Bearer k");
        assert!(KILO_CHAT_URL.starts_with("https://ai-gateway.kilo.ai/api/v1/"));
    }

    #[test]
    fn identity_persists_stable() {
        let dir = std::env::temp_dir().join(format!("9router-kilo-id-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = KiloIdentity::load_or_create(&dir);
        let second = KiloIdentity::load_or_create(&dir);
        assert_eq!(first, second);
        assert_eq!(first.task_id.len(), 36);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir.join("kilo-identity.json"))
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_and_pace() {
        let cfg = KiloConfig::resolve("", &[], None, Some("a:free, b ,a:free"), Some("abc"));
        assert_eq!(cfg.extra_ids, ["a:free", "b"]);
        assert!(cfg.pace_ms.is_nan());
        assert_eq!(cfg.headers()["authorization"], "Bearer anonymous");
        let mut pacer = KiloPacer::new(3000.0);
        let model = ModelDef {
            id: "x:free".to_string(),
            ..ModelDef::default()
        };
        assert_eq!(pacer.wait_ms(&model, 1000), 0);
        pacer.mark_start(&model, 1000);
        assert_eq!(pacer.wait_ms(&model, 2000), 2000);
        assert_eq!(pacer.wait_ms(&model, 5000), 0);
        // isFree non-suffix model shares the same bucket.
        let plain = ModelDef {
            id: "a/model".to_string(),
            ..ModelDef::default()
        };
        pacer.mark_start(&plain, 5000);
        assert_eq!(pacer.wait_ms(&plain, 6000), 2000);
        let paid = ModelDef {
            id: "a/paid".to_string(),
            paid: true,
            ..ModelDef::default()
        };
        assert_eq!(pacer.wait_ms(&paid, 6000), 0);
    }
}
