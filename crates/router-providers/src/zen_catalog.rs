//! Zen free catalog classification: which listing entries are free
//! chat models, and the model definitions built from them.
//!
//! Ported from bansos-router-go `internal/upstreams` (`ZenEntryIsFree`,
//! `ZenModelFromIndex`, the `zenSeeds` table, `zenListingModalities`,
//! `zenEntryToIndex`, and `FetchCatalog`'s pure filter loop) under
//! rust-anything: recorded through exported wrappers in a throwaway
//! bansos copy because the originals take `jsonv.Value`
//! (`porting/units/zen-catalog`). HTTP fetching stays with the
//! executor unit; [`zen_classify_catalog`] is the pure loop over an
//! already-fetched listing and models.dev index.
//!
//! `ModelDef` integer conversion follows the recorded Go amd64
//! float→int semantics on overflow/`NaN` (minimum integer); Go leaves
//! that conversion platform-defined (arm64 saturates), and real
//! catalog limits are small positives either way.

use router_translator::value::{Value, js_number, js_opt_prop, js_prop, js_truthy};

/// Zen inference base (MITM-captured from the real opencode CLI: the
/// `/inference/openai/v1` path serves; `/inference/v1/...` 429s).
pub const ZEN_INFERENCE_URL: &str = "https://opencode.ai/inference/openai/v1";
/// Zen listing base; models are at `{ZEN_MODELS_URL}/models`.
pub const ZEN_MODELS_URL: &str = "https://opencode.ai/zen/v1";
/// models.dev index the listing is merged over.
pub const MODELS_DEV_URL: &str = "https://models.dev/api.json";

/// Model compatibility flags.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Compatibility {
    pub supports_reasoning_effort: bool,
    pub supports_developer_role: bool,
    /// `""`, `"content"` or `"reasoning-field"`.
    pub thinking_format: String,
}

/// The always-zero cost object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModelCost {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

/// One catalog model. Paid models are billed to the user's own upstream
/// account: explicit request only, never a failover target or the
/// smart default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDef {
    pub id: String,
    pub name: String,
    /// `"zen"` | `"kilo"` | `"llm7"` | `"ovh"` | `"local"`.
    pub source: String,
    pub reasoning: bool,
    pub context_window: i64,
    pub max_tokens: i64,
    pub input: Vec<String>,
    pub compat: Compatibility,
    pub cost: ModelCost,
    /// `""` (chat) or `"responses"`.
    pub wire_api: String,
    pub supports_tools: Option<bool>,
    pub paid: bool,
}

impl Default for ModelDef {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            source: String::new(),
            reasoning: false,
            context_window: 0,
            max_tokens: 0,
            input: vec!["text".to_string()],
            compat: Compatibility::default(),
            cost: ModelCost::default(),
            wire_api: String::new(),
            supports_tools: None,
            paid: false,
        }
    }
}

/// Go float→int conversion as recorded on amd64: truncation in range,
/// minimum integer on overflow or `NaN` (platform-defined in Go;
/// arm64 saturates instead).
#[allow(clippy::cast_possible_truncation)] // Go conversion truncates; range checked
fn go_int_from_float(f: f64) -> i64 {
    if f.is_nan() || f >= 9_223_372_036_854_775_808.0 || f < -9_223_372_036_854_775_808.0 {
        i64::MIN
    } else {
        f as i64
    }
}

pub(crate) fn member(key: &str, value: Value) -> (String, Value) {
    (key.to_string(), value)
}

fn zero_cost() -> Value {
    Value::Object(vec![
        member("input", Value::from(0i64)),
        member("output", Value::from(0i64)),
        member("cacheRead", Value::from(0i64)),
        member("cacheWrite", Value::from(0i64)),
    ])
}

impl ModelDef {
    /// Render as the TS object: cost first (spread order), then the
    /// partial fields, `wireApi`/`paid`/`supportsTools` only when set.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let inputs: Vec<Value> = self.input.iter().map(|s| Value::from(s.as_str())).collect();
        let mut compat = Value::Object(vec![
            member(
                "supportsReasoningEffort",
                Value::Bool(self.compat.supports_reasoning_effort),
            ),
            member(
                "supportsDeveloperRole",
                Value::Bool(self.compat.supports_developer_role),
            ),
        ]);
        if !self.compat.thinking_format.is_empty() {
            compat = compat.with(
                "thinkingFormat",
                Value::from(self.compat.thinking_format.as_str()),
            );
        }
        let mut out = Value::Object(vec![
            member("cost", zero_cost()),
            member("id", Value::from(self.id.as_str())),
            member("name", Value::from(self.name.as_str())),
            member("source", Value::from(self.source.as_str())),
            member("reasoning", Value::Bool(self.reasoning)),
            member("contextWindow", Value::from(self.context_window)),
            member("maxTokens", Value::from(self.max_tokens)),
            member("input", Value::Array(inputs)),
            member("compat", compat),
        ]);
        if !self.wire_api.is_empty() {
            out = out.with("wireApi", Value::from(self.wire_api.as_str()));
        }
        if self.paid {
            out = out.with("paid", Value::Bool(true));
        }
        if let Some(tools) = self.supports_tools {
            out = out.with("supportsTools", Value::Bool(tools));
        }
        out
    }

    /// Parse a TS-shaped model object (e.g. from
    /// [`zen_model_from_index`]). Missing input defaults to `["text"]`.
    #[must_use]
    pub fn from_value(value: &Value) -> ModelDef {
        let mut model = ModelDef::default();
        if !matches!(value, Value::Object(_)) {
            return model;
        }
        model.id = js_opt_prop(value, "id").text_or_empty().to_string();
        model.name = js_opt_prop(value, "name").text_or_empty().to_string();
        model.source = js_opt_prop(value, "source").text_or_empty().to_string();
        model.reasoning = js_opt_prop(value, "reasoning").as_bool().unwrap_or(false);
        model.context_window = go_int_from_float(js_number(&js_opt_prop(value, "contextWindow")));
        model.max_tokens = go_int_from_float(js_number(&js_opt_prop(value, "maxTokens")));
        if let Value::Array(items) = js_opt_prop(value, "input") {
            model.input = items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect();
        }
        let compat = js_opt_prop(value, "compat");
        model.compat.supports_reasoning_effort = js_opt_prop(&compat, "supportsReasoningEffort")
            .as_bool()
            .unwrap_or(false);
        model.compat.supports_developer_role = js_opt_prop(&compat, "supportsDeveloperRole")
            .as_bool()
            .unwrap_or(false);
        model.compat.thinking_format = js_opt_prop(&compat, "thinkingFormat")
            .text_or_empty()
            .to_string();
        if let Some(wire) = js_opt_prop(value, "wireApi").as_str() {
            model.wire_api = wire.to_string();
        }
        if let Some(b) = value.get("supportsTools").and_then(Value::as_bool) {
            model.supports_tools = Some(b);
        }
        model.paid = js_opt_prop(value, "paid").as_bool().unwrap_or(false);
        model
    }
}

/// `modelDef(partial)`: zero cost spread under the partial's members.
pub(crate) fn make_model_def(partial: &Value) -> Value {
    match partial {
        Value::Object(members) => {
            let mut out = Value::Object(vec![member("cost", zero_cost())]);
            for (key, value) in members {
                out = out.with(key, value.clone());
            }
            out
        }
        Value::Array(items) => {
            let mut members = vec![member("cost", zero_cost())];
            for (i, item) in items.iter().enumerate() {
                members.push(member(&i.to_string(), item.clone()));
            }
            Value::Object(members)
        }
        Value::String(s) => {
            let mut members = vec![member("cost", zero_cost())];
            for (i, ch) in s.chars().enumerate() {
                members.push(member(&i.to_string(), Value::from(ch.to_string())));
            }
            Value::Object(members)
        }
        _ => Value::Object(vec![member("cost", zero_cost())]),
    }
}

/// Is this Zen listing entry free? Price evidence first: listing
/// `cost.text.input.price`, falling back to the index `cost.input`;
/// with no price evidence at all, the `-free` id suffix decides.
///
/// # Errors
/// The recorded `TypeError` when `entry` is nullish.
pub fn zen_entry_is_free(entry: &Value, indexed: &Value) -> Result<bool, String> {
    let cost = js_prop(entry, "cost")?;
    let text = js_opt_prop(&cost, "text");
    let mut input_val = js_opt_prop(&js_opt_prop(&text, "input"), "price");
    if input_val.is_nullish() {
        input_val = js_opt_prop(&js_opt_prop(indexed, "cost"), "input");
    }
    let output_val = js_opt_prop(&js_opt_prop(&text, "output"), "price");
    if input_val.is_nullish() && output_val.is_nullish() {
        let id = js_opt_prop(entry, "id");
        return Ok(id.text_or_empty().ends_with("-free"));
    }
    let input_zero = matches!(input_val, Value::Number(_)) && js_number(&input_val) == 0.0;
    let output_ok = output_val.is_nullish()
        || (matches!(output_val, Value::Number(_)) && js_number(&output_val) == 0.0);
    Ok(input_zero && output_ok)
}

struct ZenSeed {
    id: &'static str,
    name: &'static str,
    reasoning: bool,
    context_window: i64,
    max_tokens: i64,
    input: &'static [&'static str],
}

const ZEN_SEEDS: &[ZenSeed] = &[
    ZenSeed {
        id: "iceman-free",
        name: "Iceman Free",
        reasoning: true,
        context_window: 262_144,
        max_tokens: 131_072,
        input: &["text"],
    },
    ZenSeed {
        id: "hy4-flash-free",
        name: "Hy4 flash Free",
        reasoning: true,
        context_window: 1_048_576,
        max_tokens: 65_536,
        input: &["text", "image"],
    },
    ZenSeed {
        id: "tidepool-alpha-free",
        name: "Tidepool Alpha Free",
        reasoning: true,
        context_window: 1_048_576,
        max_tokens: 131_072,
        input: &["text"],
    },
    ZenSeed {
        id: "flint-40b-free",
        name: "Flint 40B Free",
        reasoning: true,
        context_window: 262_144,
        max_tokens: 65_536,
        input: &["text"],
    },
    ZenSeed {
        id: "big-pickle",
        name: "Big Pickle",
        reasoning: true,
        context_window: 200_000,
        max_tokens: 32_000,
        input: &["text"],
    },
    ZenSeed {
        id: "nemotron-3.5-lightning-free",
        name: "Nemotron 3.5 Lightning Free",
        reasoning: true,
        context_window: 262_144,
        max_tokens: 262_144,
        input: &["text"],
    },
    ZenSeed {
        id: "nemotron-3.5-super-vl-free",
        name: "Nemotron 3.5 Super VL Free",
        reasoning: true,
        context_window: 1_048_576,
        max_tokens: 131_072,
        input: &["text", "image"],
    },
    ZenSeed {
        id: "deepseek-v4.1-flash-free",
        name: "DeepSeek V4.1 Flash Free",
        reasoning: true,
        context_window: 200_000,
        max_tokens: 32_000,
        input: &["text", "image"],
    },
    ZenSeed {
        id: "mimo-v2.6-flash-free",
        name: "MiMo-V2.6-Flash Free",
        reasoning: true,
        context_window: 200_000,
        max_tokens: 32_000,
        input: &["text", "image"],
    },
    ZenSeed {
        id: "beam-free",
        name: "Beam Free",
        reasoning: true,
        context_window: 1_048_576,
        max_tokens: 131_072,
        input: &["text"],
    },
];

/// The pinned Zen seed catalog, so the daemon works before any network
/// call.
#[must_use]
pub fn zen_seed_models() -> Vec<ModelDef> {
    ZEN_SEEDS
        .iter()
        .map(|seed| ModelDef {
            id: seed.id.to_string(),
            name: seed.name.to_string(),
            source: "zen".to_string(),
            reasoning: seed.reasoning,
            context_window: seed.context_window,
            max_tokens: seed.max_tokens,
            input: seed.input.iter().map(|s| (*s).to_string()).collect(),
            ..ModelDef::default()
        })
        .collect()
}

#[allow(clippy::cast_possible_truncation, clippy::float_cmp)] // Go numValue, exact
pub(crate) fn num_value(f: f64) -> Value {
    if f == f.trunc() && f.is_finite() && f.abs() < 9e15 {
        Value::from(f as i64)
    } else {
        Value::float_js(f)
    }
}

/// Build the model definition for `id` from its merged index entry,
/// with seed defaults for known ids and generic defaults otherwise.
/// Only `text`/`image` inputs are deliverable on the chat wire.
///
/// # Errors
/// The recorded `TypeError`s when `model` is nullish or its
/// `modalities.input` is present but not an array.
pub fn zen_model_from_index(id: &str, model: &Value) -> Result<Value, String> {
    let seed = ZEN_SEEDS.iter().find(|seed| seed.id == id);
    let modalities_val = js_prop(model, "modalities")?;
    let inputs = js_opt_prop(&modalities_val, "input");
    let raw_inputs: Vec<Value> = if inputs.is_nullish() {
        match seed {
            Some(seed) => seed.input.iter().map(|s| Value::from(*s)).collect(),
            None => vec![Value::from("text")],
        }
    } else if let Value::Array(items) = &inputs {
        items.clone()
    } else {
        return Err("TypeError: (m.modalities?.input ?? seed?.input ?? [\"text\"]).filter is not a function".to_string()); // recorded-literal
    };
    let mut modalities: Vec<Value> = raw_inputs
        .into_iter()
        .filter(|item| matches!(item.as_str(), Some("text" | "image")))
        .collect();
    if modalities.is_empty() {
        modalities = vec![Value::from("text")];
    }

    let name_val = js_opt_prop(model, "name");
    let name_out = if name_val.is_nullish() {
        match seed {
            Some(seed) => Value::from(seed.name),
            None => Value::from(id),
        }
    } else {
        name_val
    };

    let reasoning_val = js_opt_prop(model, "reasoning");
    let reasoning_out = if reasoning_val.is_nullish() {
        Value::Bool(seed.is_some_and(|seed| seed.reasoning))
    } else if let Some(b) = reasoning_val.as_bool() {
        Value::Bool(b)
    } else {
        // Non-bool reasoning passes through verbatim, as recorded.
        let _ = js_truthy(&reasoning_val);
        reasoning_val.clone()
    };

    let limit_val = js_opt_prop(model, "limit");
    let ctx_val = js_opt_prop(&limit_val, "context");
    let ctx_out = if ctx_val.is_nullish() {
        Value::from(seed.map_or(128_000, |seed| seed.context_window))
    } else if matches!(ctx_val, Value::Number(_)) {
        num_value(js_number(&ctx_val))
    } else {
        ctx_val.clone()
    };
    let out_val = js_opt_prop(&limit_val, "output");
    let max_out = if out_val.is_nullish() {
        Value::from(seed.map_or(16_384, |seed| seed.max_tokens))
    } else if matches!(out_val, Value::Number(_)) {
        num_value(js_number(&out_val))
    } else {
        out_val.clone()
    };

    let partial = Value::Object(vec![
        member("id", Value::from(id)),
        member("name", name_out),
        member("source", Value::from("zen")),
        member("reasoning", reasoning_out),
        member("contextWindow", ctx_out),
        member("maxTokens", max_out),
        member("input", Value::Array(modalities)),
        member(
            "compat",
            Value::Object(vec![
                member("supportsReasoningEffort", Value::Bool(false)),
                member("supportsDeveloperRole", Value::Bool(false)),
            ]),
        ),
    ]);
    Ok(make_model_def(&partial))
}

/// Map listing modality names to model inputs (`image/png` → `image`,
/// `application/pdf` → `pdf`, anything else verbatim).
#[must_use]
pub fn zen_listing_modalities(entry: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Value::Array(items) = js_opt_prop(&js_opt_prop(entry, "modalities"), "input") {
        for item in &items {
            let modality = item.text_or_empty();
            match modality {
                "text" => out.push("text".to_string()),
                "application/pdf" => out.push("pdf".to_string()),
                _ if modality.starts_with("image/") => out.push("image".to_string()),
                _ => out.push(modality.to_string()),
            }
        }
    }
    out
}

/// Merge a listing entry over its models.dev index entry, producing
/// the shape [`zen_model_from_index`] consumes. Absent fields stay
/// `undefined` so seed defaults apply downstream.
#[must_use]
pub fn zen_entry_to_index(entry: &Value, indexed: &Value) -> Value {
    fn pick(a: Value, b: Value) -> Value {
        if a.is_nullish() { b } else { a }
    }
    let inputs = zen_listing_modalities(entry);
    let modalities = if inputs.is_empty() {
        js_opt_prop(indexed, "modalities")
    } else {
        Value::Object(vec![member(
            "input",
            Value::Array(inputs.iter().map(|s| Value::from(s.as_str())).collect()),
        )])
    };
    Value::Object(vec![
        member(
            "name",
            pick(js_opt_prop(entry, "name"), js_opt_prop(indexed, "name")),
        ),
        member(
            "reasoning",
            pick(
                js_opt_prop(
                    &js_opt_prop(&js_opt_prop(entry, "capabilities"), "reasoning"),
                    "supported",
                ),
                js_opt_prop(indexed, "reasoning"),
            ),
        ),
        member("cost", js_opt_prop(indexed, "cost")),
        member(
            "limit",
            Value::Object(vec![
                member(
                    "context",
                    pick(
                        js_opt_prop(&js_opt_prop(entry, "limit"), "context"),
                        js_opt_prop(&js_opt_prop(indexed, "limit"), "context"),
                    ),
                ),
                member(
                    "output",
                    pick(
                        js_opt_prop(&js_opt_prop(entry, "limit"), "output"),
                        js_opt_prop(&js_opt_prop(indexed, "limit"), "output"),
                    ),
                ),
            ]),
        ),
        member("modalities", modalities),
    ])
}

/// `FetchCatalog`'s pure loop: listing entries filtered to free chat
/// models (deprecated index entries dropped), merged over the index.
/// `None` is the unreachable/empty result — no entries, or nothing
/// kept. Pass [`Value::Undefined`] as `indexed` for a failed index
/// fetch, which the original tolerates.
#[must_use]
pub fn zen_classify_catalog(listing: &Value, indexed: &Value) -> Option<Vec<ModelDef>> {
    let entries: Vec<Value> = match js_opt_prop(listing, "data") {
        Value::Array(items) => items
            .into_iter()
            .filter(|entry| !js_opt_prop(entry, "id").text_or_empty().is_empty())
            .collect(),
        _ => Vec::new(),
    };
    if entries.is_empty() {
        return None;
    }
    let mut kept = Vec::new();
    for entry in &entries {
        let id = js_opt_prop(entry, "id").text_or_empty().to_string();
        let typ = js_opt_prop(entry, "type");
        if !typ.is_nullish() && typ.as_str() != Some("chat") {
            continue;
        }
        let from_index = js_opt_prop(indexed, &id);
        if js_opt_prop(&from_index, "status").as_str() == Some("deprecated") {
            continue;
        }
        match zen_entry_is_free(entry, &from_index) {
            Ok(true) => {}
            _ => continue,
        }
        let merged = zen_entry_to_index(entry, &from_index);
        if let Ok(def) = zen_model_from_index(&id, &merged) {
            kept.push(ModelDef::from_value(&def));
        }
    }
    if kept.is_empty() { None } else { Some(kept) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Value {
        Value::parse(text).expect("parse")
    }

    #[test]
    fn free_classification() {
        let paid =
            parse(r#"{"id":"x","cost":{"text":{"input":{"price":1},"output":{"price":0}}}}"#);
        assert_eq!(zen_entry_is_free(&paid, &Value::Undefined), Ok(false));
        let suffix = parse(r#"{"id":"x-free"}"#);
        assert_eq!(zen_entry_is_free(&suffix, &Value::Undefined), Ok(true));
        let indexed = parse(r#"{"cost":{"input":0}}"#);
        assert_eq!(
            zen_entry_is_free(&parse(r#"{"id":"x"}"#), &indexed),
            Ok(true)
        );
        assert!(zen_entry_is_free(&Value::Null, &Value::Undefined).is_err());
    }

    #[test]
    fn seed_defaults_and_deliverable_filter() {
        let def = zen_model_from_index("big-pickle", &parse("{}")).expect("def");
        assert!(def.to_json_string().contains("\"contextWindow\":200000"));
        let fresh = zen_model_from_index(
            "fresh-free",
            &parse(r#"{"modalities":{"input":["text","image","pdf"]}}"#),
        )
        .expect("fresh");
        assert!(
            fresh
                .to_json_string()
                .contains("\"input\":[\"text\",\"image\"]")
        );
        assert_eq!(zen_seed_models().len(), 10);
    }

    #[test]
    fn classify_catalog_filters() {
        let listing = parse(
            r#"{"data":[
                {"id":"big-pickle","type":"chat","cost":{"text":{"input":{"price":0},"output":{"price":0}}}},
                {"id":"paid-model","type":"chat","cost":{"text":{"input":{"price":1},"output":{"price":2}}}},
                {"id":"old-free","type":"chat"},
                {"id":"embed-free","type":"embedding"}
            ]}"#,
        );
        let index = parse(r#"{"old-free":{"status":"deprecated"}}"#);
        let models = zen_classify_catalog(&listing, &index).expect("kept");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "big-pickle");
        assert_eq!(zen_classify_catalog(&parse("{}"), &index), None);
    }
}
