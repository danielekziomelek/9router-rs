//! Dashboard models/misc `/api` read views: pure
//! `serde_json::Value` builders behind the handlers in
//! `lib.rs` (wired by the parent; this module only shapes).
//!
//! Shapes port 9router-go's dashboard handlers
//! (`model_inventory.go`, `model_caps.go`, `model_meta.go`,
//! `model_health.go`, `model_breaker.go`, console-log
//! handlers, chat `models_list*.go`) onto this router's two
//! keyless lanes, recorded in
//! `porting/README.md` (813/813
//! exact, gate passed). Mapping decisions where this router
//! differs from the Go original:
//!
//! - Both lanes are synthetic always-on connections (as in
//!   `dashboard_api::synthetic_connections`), so inventory
//!   always carries the `oc` and `kc` groups connected/active
//!   and routable always lists both lanes; Go only lists
//!   kilocode with a stored connection.
//! - Published ids match this router's `/v1/models`: bare
//!   catalog ids and `combo/<name>`, not Go's `oc/`/`kc/`
//!   prefixes and bare combo names. Inventory entry ids stay
//!   bare per group, as in Go.
//! - There is no disabled/alias/custom/deprecation store
//!   yet (writes are the next unit); reads come from raw
//!   top-level config fields named after the Go kv scopes
//!   (`disabledModels`, `modelAliases`, `customModels`,
//!   `modelDeprecations`, `modelHealth`) and default empty.
//! - Meta latency aggregates are zero (no request-detail
//!   latency ring is wired into this view yet) and meta
//!   covers the whole catalog, where Go only emits
//!   latency/custom rows.
//! - Synced-catalog modalities/limits overlay the models
//!   list, caps and meta views and `/v1/models` (Go
//!   capability overlay + catalog-limits fill): modalities
//!   only turn on, limits fill unset sides, own/provider
//!   caps win, Kilo keying gap honest.
//! - Breakers come from failover cooldowns only: state is
//!   always `cooling`, `failures` is 0 and `cooldowns` 1,
//!   because `Cooldowns` tracks no failure counters.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use router_core::config_store::{Combo, combo_id};
use router_core::pricing::{
    SyncedPricing, UserPricing, build_openrouter_pricing, canonical_provider,
};
use router_providers::zen_catalog::ModelDef;
use serde_json::{Map, Value, json};

use crate::dashboard_api::format_rfc3339;
use crate::failover::{find_combo, resolve_entry, resolve_model};

/// (source, canonical provider, prefix, label) per lane.
const LANES: [(&str, &str, &str, &str); 2] = [
    ("zen", "opencode", "oc", "OpenCode Free"),
    ("kilo", "kilocode", "kc", "Kilo Code"),
];

/// Foreign providers route-check reports as known but
/// unconnected (the recorded set); any other prefix is
/// `unresolved`.
const KNOWN_FOREIGN: [&str; 2] = ["claude", "deepseek"];

const DEFAULT_CONTEXT_WINDOW: i64 = 128_000;
const DEFAULT_MAX_OUTPUT: i64 = 4_096;
const REASONING_LEVELS: [&str; 4] = ["none", "low", "medium", "high"];

// ---------- raw config helpers ----------

fn raw_object<'a>(raw: &'a Map<String, Value>, key: &str) -> Option<&'a Map<String, Value>> {
    raw.get(key).and_then(Value::as_object)
}

/// Strip one leading lane spelling (`oc/`, `opencode/`, …)
/// from a stored id, returning the bare model id.
fn strip_lane_prefix<'a>(id: &'a str, spellings: &[&str]) -> &'a str {
    for spelling in spellings {
        if let Some(rest) = id.strip_prefix(spelling).and_then(|r| r.strip_prefix('/')) {
            return rest;
        }
    }
    id
}

/// Disabled bare ids for one lane/combo bucket set: every
/// bucket spelling in `spellings` contributes its ids,
/// normalized to bare form (Go's disabled index also adds
/// stripped variants; the bare set is what the views test).
fn disabled_ids(raw: &Map<String, Value>, spellings: &[&str]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(buckets) = raw_object(raw, "disabledModels") else {
        return out;
    };
    for spelling in spellings {
        let Some(ids) = buckets.get(*spelling).and_then(Value::as_array) else {
            continue;
        };
        for id in ids.iter().filter_map(Value::as_str) {
            let bare = strip_lane_prefix(id.trim(), spellings).trim();
            if !bare.is_empty() {
                out.insert(bare.to_string());
            }
        }
    }
    out
}

fn lane_disabled(raw: &Map<String, Value>, canonical: &str, prefix: &str) -> BTreeSet<String> {
    disabled_ids(raw, &[prefix, canonical])
}

fn combo_disabled(raw: &Map<String, Value>) -> BTreeSet<String> {
    disabled_ids(raw, &["combos", "combo"])
}

/// `modelAliases` as name -> target; JSON-quoted values are
/// unquoted (Go `parseJSONString`), non-strings drop.
fn alias_map(raw: &Map<String, Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(aliases) = raw_object(raw, "modelAliases") {
        for (name, value) in aliases {
            if let Some(text) = value.as_str() {
                let target =
                    serde_json::from_str::<String>(text).unwrap_or_else(|_| text.to_string());
                out.insert(name.clone(), target);
            }
        }
    }
    out
}

/// Custom model rows: array form as stored, or object form
/// (Go kv map) sorted by canonical JSON for determinism.
fn custom_rows(raw: &Map<String, Value>) -> Vec<Value> {
    match raw.get("customModels") {
        Some(Value::Array(rows)) => rows.clone(),
        Some(Value::Object(rows)) => {
            let mut values: Vec<Value> = rows.values().cloned().collect();
            values.sort_by_key(Value::to_string);
            values
        }
        _ => Vec::new(),
    }
}

fn lane_models<'a>(catalog: &'a [ModelDef], source: &str) -> Vec<&'a ModelDef> {
    let mut seen = BTreeSet::new();
    catalog
        .iter()
        .filter(|model| model.source == source && seen.insert(model.id.as_str()))
        .collect()
}

fn error_value(message: &str, code: &str) -> Value {
    json!({
        "error": {
            "message": message,
            "type": "invalid_request_error",
            "code": code,
        }
    })
}

// ---------- inventory ----------

fn inventory_entry(id: &str, name: Option<&str>, disabled: bool) -> Value {
    let mut entry = Map::new();
    entry.insert("id".into(), json!(id));
    if let Some(name) = name.filter(|name| !name.is_empty()) {
        entry.insert("name".into(), json!(name));
    }
    // Go's json/v2 omitempty keeps false booleans.
    entry.insert("custom".into(), json!(false));
    entry.insert("disabled".into(), json!(disabled));
    Value::Object(entry)
}

/// `GET /api/models/inventory`: combos group first (only
/// when combos exist, as in Go), then the two lane groups;
/// entries sorted by id, disabled-but-absent ids kept.
pub fn inventory_view(catalog: &[ModelDef], combos: &[Combo], raw: &Map<String, Value>) -> Value {
    let mut providers = Vec::new();
    if !combos.is_empty() {
        let disabled = combo_disabled(raw);
        let mut names: Vec<&str> = combos
            .iter()
            .map(|combo| combo.name.as_str())
            .filter(|name| !name.is_empty())
            .collect();
        names.sort_unstable();
        names.dedup();
        let models: Vec<Value> = names
            .iter()
            .map(|name| inventory_entry(name, None, disabled.contains(*name)))
            .collect();
        providers.push(json!({
            "provider": "combos",
            "id": "combos",
            "kind": "combos",
            "label": "Combos",
            "connected": true,
            "active": true,
            "models": models,
        }));
    }
    for (source, canonical, prefix, label) in LANES {
        let disabled = lane_disabled(raw, canonical, prefix);
        let mut entries: BTreeMap<String, Value> = BTreeMap::new();
        for model in lane_models(catalog, source) {
            entries.insert(
                model.id.clone(),
                inventory_entry(&model.id, Some(&model.name), disabled.contains(&model.id)),
            );
        }
        for id in &disabled {
            entries
                .entry(id.clone())
                .or_insert_with(|| inventory_entry(id, None, true));
        }
        providers.push(json!({
            "provider": prefix,
            "id": canonical,
            "label": label,
            "connected": true,
            "active": true,
            "models": entries.into_values().collect::<Vec<_>>(),
        }));
    }
    json!({ "providers": providers })
}

// ---------- routable + /api/models ----------

enum Published<'a> {
    Combo(&'a Combo),
    Model(&'a ModelDef),
}

/// The published listing shared by routable and
/// `/api/models`: combos first, then Zen, then Kilo, in
/// catalog order, disabled entries excluded.
fn published<'a>(
    catalog: &'a [ModelDef],
    combos: &'a [Combo],
    raw: &Map<String, Value>,
) -> Vec<(String, Published<'a>)> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let disabled_combos = combo_disabled(raw);
    for combo in combos {
        if combo.name.is_empty() || disabled_combos.contains(&combo.name) {
            continue;
        }
        let id = combo_id(&combo.name);
        if seen.insert(id.clone()) {
            out.push((id, Published::Combo(combo)));
        }
    }
    for (source, canonical, prefix, _) in LANES {
        let disabled = lane_disabled(raw, canonical, prefix);
        for model in lane_models(catalog, source) {
            if disabled.contains(&model.id) {
                continue;
            }
            if seen.insert(model.id.clone()) {
                out.push((model.id.clone(), Published::Model(model)));
            }
        }
    }
    out
}

/// `GET /api/models/routable`: published ids (combos as
/// `combo/<name>`, models bare), disabled excluded.
pub fn routable_view(catalog: &[ModelDef], combos: &[Combo], raw: &Map<String, Value>) -> Value {
    let models: Vec<String> = published(catalog, combos, raw)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    json!({ "models": models })
}

fn model_vision(model: &ModelDef) -> bool {
    model.input.iter().any(|input| input == "image")
}

fn model_audio(model: &ModelDef) -> bool {
    model.input.iter().any(|input| input == "audio")
}

fn thinking_levels(reasoning: bool) -> Vec<&'static str> {
    if reasoning {
        REASONING_LEVELS.to_vec()
    } else {
        Vec::new()
    }
}

/// Capability flags shared by the detail/caps shapes.
#[derive(Default)]
#[allow(clippy::struct_excessive_bools)] // mirrors Go Capabilities flags
struct CapsFlags {
    vision: bool,
    pdf: bool,
    audio_input: bool,
    video_input: bool,
    search: bool,
    tools: bool,
    reasoning: bool,
    free: bool,
}

/// Go `CapabilitiesDetail` key set from a catalog row.
fn capabilities_value(flags: &CapsFlags, context_window: i64, max_output: i64) -> Value {
    let mut caps = json!({
        "vision": flags.vision,
        "pdf": flags.pdf,
        "audioInput": flags.audio_input,
        "videoInput": flags.video_input,
        "imageOutput": false,
        "audioOutput": false,
        "search": flags.search,
        "tools": flags.tools,
        "reasoning": flags.reasoning,
        "jailbreak": false,
        "thinkingFormat": null,
        "thinkingCanDisable": false,
        "thinkingRange": null,
        "thinkingEffortSupported": flags.reasoning,
    });
    if context_window > 0 {
        caps["contextWindow"] = json!(context_window);
    }
    if max_output > 0 {
        caps["maxOutput"] = json!(max_output);
    }
    caps
}

/// One catalog row's effective caps/limits with the synced
/// catalog overlaid (Go `GetCapabilitiesForModel` step 5 +
/// `GetCapabilitiesDetailForModel` catalog-limits fill):
/// synced modalities only turn vision/pdf/audio/video on,
/// synced limits fill only a side the catalog row leaves
/// unset, then the 128k/4k defaults. Provider keying is
/// the canonical lane provider, so the Zen lane reads
/// models.dev `opencode` rows and the Kilo lane keeps
/// Go's keying gap (kc/kilocode never reach `kilo` rows).
fn synced_overlay(model: &ModelDef, synced: &SyncedPricing) -> (CapsFlags, i64, i64) {
    let provider = canonical_provider(&model.source);
    let declared = synced.lookup_modalities(&provider, &model.id);
    let limits = synced.lookup_limits(&provider, &model.id);
    let fill = |own: i64, synced_side: Option<i64>, default: i64| {
        if own > 0 {
            own
        } else if let Some(side) = synced_side.filter(|side| *side > 0) {
            side
        } else {
            default
        }
    };
    (
        CapsFlags {
            vision: model_vision(model) || declared.is_some_and(|m| m.vision),
            pdf: declared.is_some_and(|m| m.pdf),
            audio_input: model_audio(model) || declared.is_some_and(|m| m.audio_input),
            video_input: declared.is_some_and(|m| m.video_input),
            tools: model.supports_tools.unwrap_or(true),
            reasoning: model.reasoning,
            ..CapsFlags::default()
        },
        fill(
            model.context_window,
            limits.map(|l| l.context_window),
            DEFAULT_CONTEXT_WINDOW,
        ),
        fill(
            model.max_tokens,
            limits.map(|l| l.max_output),
            DEFAULT_MAX_OUTPUT,
        ),
    )
}

/// `/v1/models` capability block for one catalog row:
/// same synced overlay as the dashboard list, so the two
/// surfaces can never disagree.
pub fn model_capabilities_value(model: &ModelDef, synced: &SyncedPricing) -> (Value, i64, i64) {
    let (flags, context, output) = synced_overlay(model, synced);
    (capabilities_value(&flags, context, output), context, output)
}

/// `/v1/models` combo capability block (narrowest leaf).
pub fn combo_capabilities_value(
    catalog: &[ModelDef],
    combos: &[Combo],
    combo: &Combo,
    synced: &SyncedPricing,
) -> Option<(Value, i64, i64)> {
    combo_aggregate(catalog, combos, combo, synced)
        .map(|(context, output, caps)| (caps, context, output))
}

/// Leaf models of a combo (nested combos recurse, unknown
/// members contribute `None`); depth-capped like Go.
fn combo_leaves<'a>(
    catalog: &'a [ModelDef],
    combos: &'a [Combo],
    combo: &'a Combo,
    depth: usize,
    out: &mut Vec<Option<&'a ModelDef>>,
) {
    if depth > 8 {
        return;
    }
    for member in &combo.models {
        let member = member.trim();
        if member.is_empty() {
            continue;
        }
        if let Some(nested) = find_combo(combos, member, |id| resolve_entry(catalog, id).is_some())
        {
            combo_leaves(catalog, combos, nested, depth + 1, out);
            continue;
        }
        out.push(resolve_entry(catalog, member));
    }
}

/// Combo entry limits/capabilities: narrowest leaf window
/// and output (unknown leaf = the 128k/4k floor), vision /
/// reasoning fold with `some`, tools requires every leaf.
/// `None` for an empty combo (Go omits the keys entirely).
fn combo_aggregate(
    catalog: &[ModelDef],
    combos: &[Combo],
    combo: &Combo,
    synced: &SyncedPricing,
) -> Option<(i64, i64, Value)> {
    let mut leaves = Vec::new();
    combo_leaves(catalog, combos, combo, 0, &mut leaves);
    if leaves.is_empty() {
        return None;
    }
    let mut context = i64::MAX;
    let mut output = i64::MAX;
    let mut vision = false;
    let mut pdf = false;
    let mut audio = false;
    let mut video = false;
    let mut reasoning = false;
    let mut tools = true;
    for leaf in leaves {
        let (leaf_context, leaf_output) = match leaf {
            Some(model) => {
                let (flags, context, output) = synced_overlay(model, synced);
                vision |= flags.vision;
                pdf |= flags.pdf;
                audio |= flags.audio_input;
                video |= flags.video_input;
                reasoning |= model.reasoning;
                tools &= model.supports_tools.unwrap_or(true);
                (context, output)
            }
            None => (DEFAULT_CONTEXT_WINDOW, DEFAULT_MAX_OUTPUT),
        };
        context = context.min(leaf_context);
        output = output.min(leaf_output);
    }
    Some((
        context,
        output,
        capabilities_value(
            &CapsFlags {
                vision,
                pdf,
                audio_input: audio,
                video_input: video,
                tools,
                reasoning,
                ..CapsFlags::default()
            },
            context,
            output,
        ),
    ))
}

/// OpenRouter-shaped pricing JSON for one provider/model
/// (Go `BuildOpenRouterPricing`): zero object for free ids,
/// `None` (key omitted) when nothing prices the model.
pub(crate) fn model_pricing_value(
    provider: &str,
    model: &str,
    user: &UserPricing,
    synced: &SyncedPricing,
) -> Option<Value> {
    build_openrouter_pricing(provider, model, user, synced)
        .and_then(|pricing| serde_json::to_value(pricing).ok())
}

/// First flattened combo leaf's (provider, model) pricing
/// seed, Go combo pricing: inherit from the first leaf even
/// when it does not resolve (then split its `provider/model`
/// spelling), never from a later leaf.
fn first_leaf_seed<'a>(
    catalog: &'a [ModelDef],
    combos: &'a [Combo],
    combo: &'a Combo,
    depth: usize,
) -> Option<(String, String)> {
    if depth > 8 {
        return None;
    }
    for member in &combo.models {
        let member = member.trim();
        if member.is_empty() {
            continue;
        }
        if let Some(nested) = find_combo(combos, member, |id| resolve_entry(catalog, id).is_some())
        {
            if let Some(seed) = first_leaf_seed(catalog, combos, nested, depth + 1) {
                return Some(seed);
            }
            continue;
        }
        if let Some(model) = resolve_entry(catalog, member) {
            return Some((canonical_provider(&model.source), model.id.clone()));
        }
        if let Some((provider, model)) = member.split_once('/')
            && !provider.is_empty()
            && !model.is_empty()
        {
            return Some((provider.to_string(), model.to_string()));
        }
        return None;
    }
    None
}

/// Combo pricing from its first leaf (shared by `/api/models`
/// and `/v1/models`).
pub(crate) fn combo_pricing_value(
    catalog: &[ModelDef],
    combos: &[Combo],
    combo: &Combo,
    user: &UserPricing,
    synced: &SyncedPricing,
) -> Option<Value> {
    let (provider, model) = first_leaf_seed(catalog, combos, combo, 0)?;
    model_pricing_value(&provider, &model, user, synced)
}

/// `GET /api/models`: Go's all-mode list envelope
/// (`object`/`mode`/`connections`, entries duplicated
/// under `data` and `models` for the Pi editor) over the
/// published listing. `connections` is the two synthetic
/// lanes. Pricing is the `OpenRouter` shape from the pricing
/// tables/user overlay, omitted when unpriced.
pub fn models_list_view(
    catalog: &[ModelDef],
    combos: &[Combo],
    raw: &Map<String, Value>,
    user: &UserPricing,
    synced: &SyncedPricing,
) -> Value {
    let mut data = Vec::new();
    for (id, entry) in published(catalog, combos, raw) {
        let value = match entry {
            Published::Combo(combo) => {
                let mut object = json!({
                    "id": id,
                    "object": "model",
                    "owned_by": "combo",
                });
                if let Some((context, output, caps)) =
                    combo_aggregate(catalog, combos, combo, synced)
                {
                    object["capabilities"] = caps;
                    object["context_length"] = json!(context);
                    object["max_completion_tokens"] = json!(output);
                }
                if let Some(pricing) = combo_pricing_value(catalog, combos, combo, user, synced) {
                    object["pricing"] = pricing;
                }
                object
            }
            Published::Model(model) => {
                let (flags, context, output) = synced_overlay(model, synced);
                let mut object = json!({
                    "id": id,
                    "object": "model",
                    "owned_by": model.source,
                    "capabilities": capabilities_value(&flags, context, output),
                    "context_length": context,
                    "max_completion_tokens": output,
                });
                let levels = thinking_levels(model.reasoning);
                if !levels.is_empty() {
                    object["thinking_levels"] = json!(levels);
                }
                if let Some(pricing) =
                    model_pricing_value(&canonical_provider(&model.source), &model.id, user, synced)
                {
                    object["pricing"] = pricing;
                }
                object
            }
        };
        data.push(value);
    }
    json!({
        "object": "list",
        "mode": "all",
        "connections": LANES.len(),
        "data": data.clone(),
        "models": data,
    })
}

// ---------- meta ----------

fn meta_entry(
    provider: &str,
    model: &str,
    context_window: i64,
    kind: &str,
    vision: bool,
    reasoning: bool,
    audio_input: bool,
) -> Value {
    json!({
        "provider": provider,
        "model": model,
        "ttftMs": 0,
        "totalMs": 0,
        "samples": 0,
        "contextWindow": context_window,
        "kind": kind,
        "vision": vision,
        "reasoning": reasoning,
        "audioInput": audio_input,
    })
}

/// `GET /api/models/meta`: per-model metadata keyed
/// `"<provider>|<model>"` under both the canonical and
/// prefix spellings (Go republishes the prefix key).
/// Catalog rows carry kind `""` (`jev-1.13-free` is
/// `systemone`, as recorded); custom rows from raw config
/// merge in with their declared kind/caps.
#[allow(clippy::too_many_lines)] // catalog + custom synced merge
pub fn meta_view(catalog: &[ModelDef], raw: &Map<String, Value>, synced: &SyncedPricing) -> Value {
    let mut meta: BTreeMap<String, Value> = BTreeMap::new();
    for (source, canonical, prefix, _) in LANES {
        for model in lane_models(catalog, source) {
            let kind = if model.id == "jev-1.13-free" {
                "systemone"
            } else {
                ""
            };
            // Synced snapshot fills only what the catalog
            // row leaves unset (Go meta caps overlay);
            // own context wins, no 128k default in meta.
            let (flags, context, _) = synced_overlay(model, synced);
            let context = if model.context_window > 0 {
                model.context_window
            } else if context == DEFAULT_CONTEXT_WINDOW
                && synced
                    .lookup_limits(canonical, &model.id)
                    .is_none_or(|l| l.context_window <= 0)
            {
                0
            } else {
                context
            };
            let entry = meta_entry(
                canonical,
                &model.id,
                context,
                kind,
                flags.vision,
                model.reasoning,
                flags.audio_input,
            );
            meta.insert(format!("{canonical}|{}", model.id), entry.clone());
            meta.insert(format!("{prefix}|{}", model.id), entry);
        }
    }
    for row in custom_rows(raw) {
        let Some(row) = row.as_object() else { continue };
        let (Some(alias), Some(id)) = (
            row.get("providerAlias").and_then(Value::as_str),
            row.get("id").and_then(Value::as_str),
        ) else {
            continue;
        };
        if alias.is_empty() || id.is_empty() {
            continue;
        }
        let caps = row.get("caps").and_then(Value::as_object);
        let flag = |key: &str| {
            caps.and_then(|caps| caps.get(key))
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        let kind = row
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_lowercase();
        let declared_context = row
            .get("contextWindow")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        let synced_modalities = synced.lookup_modalities(alias, id);
        let context = if declared_context > 0 {
            declared_context
        } else {
            synced
                .lookup_limits(alias, id)
                .map_or(0, |limits| limits.context_window.max(0))
        };
        let key = format!("{alias}|{id}");
        match meta.get_mut(&key) {
            Some(existing) => {
                if context > 0 {
                    existing["contextWindow"] = json!(context);
                }
                if !kind.is_empty() {
                    existing["kind"] = json!(kind);
                }
                for (field, value) in [
                    (
                        "vision",
                        flag("vision") || synced_modalities.is_some_and(|m| m.vision),
                    ),
                    ("reasoning", flag("reasoning")),
                    (
                        "audioInput",
                        flag("audio")
                            || flag("audioInput")
                            || synced_modalities.is_some_and(|m| m.audio_input),
                    ),
                ] {
                    if value {
                        existing[field] = json!(true);
                    }
                }
            }
            None => {
                meta.insert(
                    key,
                    meta_entry(
                        alias,
                        id,
                        context,
                        &kind,
                        flag("vision") || synced_modalities.is_some_and(|m| m.vision),
                        flag("reasoning"),
                        flag("audio")
                            || flag("audioInput")
                            || synced_modalities.is_some_and(|m| m.audio_input),
                    ),
                );
            }
        }
    }
    json!({ "meta": meta })
}

// ---------- disabled / alias / custom / deprecations ----------

/// `GET /api/models/disabled`: the bare bucket map (Go
/// serves the kv scope verbatim, not a `{disabled: …}`
/// wrapper; the UI tolerates the bare form). The
/// `?provider=` ids form is not called by the UI and the
/// Go handler ignores the query, so it is not implemented.
pub fn disabled_view(raw: &Map<String, Value>) -> Value {
    raw.get("disabledModels")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}))
}

/// `GET /api/models/alias`: `{aliases: {name: target}}`.
pub fn alias_view(raw: &Map<String, Value>) -> Value {
    json!({ "aliases": alias_map(raw) })
}

/// `GET /api/models/custom`: `{models: [rows]}` from raw
/// config (empty until the writes unit lands).
pub fn custom_view(raw: &Map<String, Value>) -> Value {
    json!({ "models": custom_rows(raw) })
}

/// `GET /api/models/deprecations[?provider=]`: rows keyed
/// `"<provider>/<model>"`, empty provider/model rows
/// dropped, provider query filters exactly (Go semantics;
/// the echoed `provider` is the trimmed query or `""`).
pub fn deprecations_view(raw: &Map<String, Value>, provider: &str) -> Value {
    let provider = provider.trim();
    let mut out = Map::new();
    if let Some(rows) = raw_object(raw, "modelDeprecations") {
        for (key, row) in rows {
            let Some(row) = row.as_object() else { continue };
            let text = |field: &str| row.get(field).and_then(Value::as_str).unwrap_or_default();
            let (row_provider, model) = (text("provider"), text("model"));
            if row_provider.is_empty() || model.is_empty() {
                continue;
            }
            if !provider.is_empty() && row_provider != provider {
                continue;
            }
            let mut entry = json!({
                "provider": row_provider,
                "model": model,
                "status": text("status"),
            });
            for field in ["message", "successor", "detectedAt", "cooldownUntil"] {
                let value = text(field);
                if !value.is_empty() {
                    entry[field] = json!(value);
                }
            }
            out.insert(key.clone(), entry);
        }
    }
    json!({ "provider": provider, "deprecations": out })
}

// ---------- health ----------

/// `GET /api/models/health`: `{config, audit, failures}`
/// with Go's config defaults and clamps (intervalMin
/// outside 1..=1440 -> 60, threshold <2 -> 3 and >100 ->
/// 100, scope not history/failed -> history; wrong-typed
/// fields fall back). Audit/failures read from nested
/// `modelHealth.audit` / `modelHealth.failures` raw fields
/// (or `audit`/`failures` inside `modelHealth`).
pub fn health_view(raw: &Map<String, Value>) -> Value {
    let stored = raw_object(raw, "modelHealth");
    let field = |key: &str| stored.and_then(|stored| stored.get(key));
    let enabled = field("enabled").and_then(Value::as_bool).unwrap_or(false);
    let auto_enable = field("autoEnable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut interval_min = field("intervalMin").and_then(Value::as_i64).unwrap_or(60);
    if !(1..=1440).contains(&interval_min) {
        interval_min = 60;
    }
    let mut threshold = field("threshold").and_then(Value::as_i64).unwrap_or(3);
    if threshold < 2 {
        threshold = 3;
    } else if threshold > 100 {
        threshold = 100;
    }
    let scope = match field("scope").and_then(Value::as_str).map(str::trim) {
        Some("failed") => "failed",
        _ => "history",
    };

    let audit_raw = raw
        .get("modelHealth.audit")
        .or_else(|| field("audit"))
        .and_then(Value::as_array);
    let audit: Vec<Value> = audit_raw.map_or_else(Vec::new, |rows| {
        rows.iter()
            .filter_map(Value::as_object)
            .map(|row| {
                let text = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or_default();
                let mut entry = json!({
                    "provider": text("provider"),
                    "model": text("model"),
                    "action": text("action"),
                    "actor": text("actor"),
                    "at": text("at"),
                });
                let reason = text("reason");
                if !reason.is_empty() {
                    entry["reason"] = json!(reason);
                }
                entry
            })
            .collect()
    });

    let failures_raw = raw
        .get("modelHealth.failures")
        .or_else(|| field("failures"))
        .and_then(Value::as_object);
    let mut failures = Map::new();
    if let Some(rows) = failures_raw {
        for (key, row) in rows {
            // Lenient decode: a bad row still appears, zeroed.
            let row = row.as_object();
            let text = |field: &str| {
                row.and_then(|row| row.get(field))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            };
            let flag = |field: &str| {
                row.and_then(|row| row.get(field))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            };
            let count = row
                .and_then(|row| row.get("count"))
                .and_then(Value::as_i64)
                .unwrap_or_default()
                .max(0);
            let mut entry = json!({
                "count": count,
                "disabledByScheduler": flag("disabledByScheduler"),
                "everProbed": flag("everProbed"),
            });
            for field in ["lastError", "lastFailedAt", "resetAt"] {
                let value = text(field);
                if !value.is_empty() {
                    entry[field] = json!(value);
                }
            }
            failures.insert(key.clone(), entry);
        }
    }

    json!({
        "config": {
            "enabled": enabled,
            "intervalMin": interval_min,
            "threshold": threshold,
            "scope": scope,
            "autoEnable": auto_enable,
        },
        "audit": audit,
        "failures": failures,
    })
}

// ---------- caps ----------

fn caps_entry(flags: &CapsFlags, context_window: i64, max_output: i64) -> Value {
    json!({
        "vision": flags.vision,
        "search": flags.search,
        "reasoning": flags.reasoning,
        "jailbreak": false,
        "contextWindow": if context_window > 0 { context_window } else { DEFAULT_CONTEXT_WINDOW },
        "maxOutput": if max_output > 0 { max_output } else { DEFAULT_MAX_OUTPUT },
        "thinkingLevels": thinking_levels(flags.reasoning),
        "free": flags.free,
    })
}

/// `GET /api/models/caps?provider=`: per-model capability
/// map for one lane. Spellings `oc`/`opencode`/`zen` and
/// `kc`/`kilocode`/`kilo` resolve; missing provider is
/// Go's 400, unknown provider its 404 (compatible-prefix
/// providers get the recorded empty 200). A known lane
/// with an empty catalog returns empty caps (Go has a
/// static catalog; ours is fetched). Custom rows merge
/// when their alias matches the queried spelling or the
/// canonical id (recorded rule): declared flags OR in,
/// catalog limits win on collision.
#[allow(clippy::too_many_lines, clippy::single_match_else)] // lane resolution + override merge
pub fn caps_view(
    catalog: &[ModelDef],
    raw: &Map<String, Value>,
    provider: &str,
    synced: &SyncedPricing,
) -> (u16, Value) {
    let provider = provider.trim();
    if provider.is_empty() {
        return (400, error_value("provider is required", "bad_request"));
    }
    let lane = LANES.iter().find(|(source, canonical, prefix, _)| {
        provider == *canonical || provider == *prefix || provider == *source
    });
    let Some((source, canonical, _, _)) = lane else {
        if provider.starts_with("openai-compatible") || provider.starts_with("anthropic-compatible")
        {
            return (200, json!({ "provider": provider, "caps": {} }));
        }
        return (
            404,
            error_value("unknown provider or no static models", "model_not_found"),
        );
    };
    let mut caps: BTreeMap<String, Value> = BTreeMap::new();
    for model in lane_models(catalog, source) {
        // Go caps reads GetCapabilitiesDetailForModel:
        // synced modalities turn vision on, synced limits
        // fill unset sides before the 128k/4k defaults.
        let (flags, context, output) = synced_overlay(model, synced);
        caps.insert(
            model.id.clone(),
            caps_entry(
                &CapsFlags {
                    vision: flags.vision,
                    reasoning: model.reasoning,
                    free: !model.paid,
                    ..CapsFlags::default()
                },
                context,
                output,
            ),
        );
    }
    for row in custom_rows(raw) {
        let Some(row) = row.as_object() else { continue };
        let (Some(alias), Some(id)) = (
            row.get("providerAlias").and_then(Value::as_str),
            row.get("id").and_then(Value::as_str),
        ) else {
            continue;
        };
        if alias != provider && alias != *canonical {
            continue;
        }
        let declared = row.get("caps").and_then(Value::as_object);
        let flag = |key: &str| {
            declared
                .and_then(|caps| caps.get(key))
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        match caps.get_mut(id) {
            Some(existing) => {
                for (field, value) in [
                    ("vision", flag("vision")),
                    ("search", flag("search")),
                    ("reasoning", flag("reasoning")),
                ] {
                    if value {
                        existing[field] = json!(true);
                    }
                }
                if existing["reasoning"].as_bool() == Some(true)
                    && existing["thinkingLevels"]
                        .as_array()
                        .is_some_and(Vec::is_empty)
                {
                    existing["thinkingLevels"] = json!(REASONING_LEVELS);
                }
            }
            None => {
                let limits = synced.lookup_limits(alias, id);
                let fill = |own: i64, side: Option<i64>| {
                    if own > 0 { own } else { side.unwrap_or(0) }
                };
                caps.insert(
                    id.to_string(),
                    caps_entry(
                        &CapsFlags {
                            vision: flag("vision")
                                || synced
                                    .lookup_modalities(alias, id)
                                    .is_some_and(|m| m.vision),
                            search: flag("search"),
                            reasoning: flag("reasoning"),
                            ..CapsFlags::default()
                        },
                        fill(
                            row.get("contextWindow")
                                .and_then(Value::as_i64)
                                .unwrap_or_default(),
                            limits.map(|l| l.context_window),
                        ),
                        fill(
                            row.get("maxOutput")
                                .and_then(Value::as_i64)
                                .unwrap_or_default(),
                            limits.map(|l| l.max_output),
                        ),
                    ),
                );
            }
        }
    }
    // Per-model caps overrides (stub sweep) merge over the
    // detected block: pinned fields win, Auto fields keep
    // the detected value.
    if let Some(all) = raw_object(raw, "modelCapsOverrides") {
        for spelling in [canonical, provider] {
            let Some(models) = all.get(spelling).and_then(Value::as_object) else {
                continue;
            };
            for (model, override_caps) in models {
                let Some(override_caps) = override_caps.as_object() else {
                    continue;
                };
                let entry = caps
                    .entry(model.clone())
                    .or_insert_with(|| caps_entry(&CapsFlags::default(), 0, 0));
                for (field, value) in override_caps {
                    entry[field] = value.clone();
                }
                if entry["reasoning"].as_bool() == Some(true)
                    && entry["thinkingLevels"]
                        .as_array()
                        .is_some_and(Vec::is_empty)
                {
                    entry["thinkingLevels"] = json!(REASONING_LEVELS);
                }
                if entry["reasoning"].as_bool() == Some(false) {
                    entry["thinkingLevels"] = json!([]);
                }
            }
        }
    }
    (200, json!({ "provider": canonical, "caps": caps }))
}

// ---------- route-check ----------

enum Route {
    /// Servable by this lane (canonical provider).
    Lane(&'static str),
    /// Known foreign provider, no connection here.
    Foreign(String),
    /// Prefix names a lane but no such model (Go resolves
    /// by prefix alone; this router dispatches by catalog,
    /// so the verdict is unresolved with the lane named).
    LaneUnknown(&'static str),
    /// Nothing resolves; provider set when a prefix was given.
    Unresolved(Option<String>),
    /// Combo: judge by members.
    Combo(Vec<String>),
}

fn resolve_route(
    catalog: &[ModelDef],
    combos: &[Combo],
    aliases: &BTreeMap<String, String>,
    id: &str,
    depth: usize,
) -> Route {
    if depth > 8 {
        return Route::Unresolved(None);
    }
    if let Some(combo) = find_combo(combos, id, |candidate| {
        resolve_model(catalog, candidate).is_some()
    }) {
        if !combo.models.is_empty() {
            return Route::Combo(combo.models.clone());
        }
        // An empty combo falls through to bare resolution
        // (recorded: passthrough providers claim the id).
        if id.contains('/') {
            return Route::Unresolved(Some("combo".to_string()));
        }
    }
    if let Some(target) = aliases.get(id) {
        return resolve_route(catalog, combos, aliases, target, depth + 1);
    }
    let Some((prefix, model)) = id.split_once('/') else {
        return match resolve_model(catalog, id) {
            Some(found) => match LANES.iter().find(|(source, ..)| *source == found.source) {
                Some((_, canonical, _, _)) => Route::Lane(canonical),
                None => Route::Unresolved(None),
            },
            None => Route::Unresolved(None),
        };
    };
    if prefix.is_empty() || model.is_empty() {
        return Route::Unresolved(None);
    }
    if prefix == "combo" {
        return Route::Unresolved(Some("combo".to_string()));
    }
    if let Some((source, canonical, _, _)) =
        LANES.iter().find(|(source, canonical, lane_prefix, _)| {
            prefix == *canonical || prefix == *lane_prefix || prefix == *source
        })
    {
        let lane: Vec<ModelDef> = lane_models(catalog, source).into_iter().cloned().collect();
        return if resolve_model(&lane, model).is_some() {
            Route::Lane(canonical)
        } else {
            Route::LaneUnknown(canonical)
        };
    }
    if KNOWN_FOREIGN.contains(&prefix) {
        return Route::Foreign(prefix.to_string());
    }
    Route::Unresolved(Some(prefix.to_string()))
}

fn route_verdict(
    catalog: &[ModelDef],
    combos: &[Combo],
    aliases: &BTreeMap<String, String>,
    id: &str,
    depth: usize,
) -> Value {
    match resolve_route(catalog, combos, aliases, id, depth) {
        Route::Lane(provider) => json!({ "routable": true, "provider": provider }),
        Route::Foreign(provider) => json!({
            "routable": false,
            "provider": provider,
            "reason": "no_active_connection",
        }),
        Route::LaneUnknown(provider) => json!({
            "routable": false,
            "provider": provider,
            "reason": "unresolved",
        }),
        Route::Unresolved(provider) => match provider {
            Some(provider) => json!({
                "routable": false,
                "provider": provider,
                "reason": "unresolved",
            }),
            None => json!({ "routable": false, "reason": "unresolved" }),
        },
        Route::Combo(members) => {
            // First servable member wins; otherwise the first
            // resolved provider names the failure (recorded).
            let mut first: Option<Value> = None;
            for member in &members {
                let verdict = route_verdict(catalog, combos, aliases, member.trim(), depth + 1);
                if verdict["routable"].as_bool() == Some(true) {
                    return verdict;
                }
                if first.is_none() && verdict.get("provider").is_some() {
                    first = Some(verdict);
                }
            }
            first.unwrap_or_else(|| json!({ "routable": false, "reason": "unresolved" }))
        }
    }
}

/// `GET /api/models/route-check?id=`: blank id is Go's
/// 400; otherwise `{routable, provider?, reason?}` judged
/// against the live catalog/combos/aliases. Disabled
/// state does not affect the verdict (not recorded in Go;
/// routable is the disabled-filtered surface).
pub fn route_check_view(
    catalog: &[ModelDef],
    combos: &[Combo],
    raw: &Map<String, Value>,
    id: &str,
) -> (u16, Value) {
    let id = id.trim();
    if id.is_empty() {
        return (
            400,
            error_value("missing id query parameter", "bad_request"),
        );
    }
    let aliases = alias_map(raw);
    (200, route_verdict(catalog, combos, &aliases, id, 0))
}

// ---------- console logs ----------

/// Normalize a level spelling to debug/info/warn/error;
/// unknown spellings read as info (Go's zero-Level
/// fallback).
pub fn normalize_console_level(level: &str) -> &'static str {
    match level.trim().to_lowercase().as_str() {
        "debug" | "trace" | "dbg" => "debug",
        "warn" | "warning" | "wrn" => "warn",
        "error" | "err" => "error",
        _ => "info",
    }
}

/// `GET /api/translator/console-logs/level`:
/// `{success: true, level}` for the configured level the
/// parent passes (`EnvFilter` spelling normalized).
pub fn console_level_view(level: &str) -> Value {
    json!({ "success": true, "level": normalize_console_level(level) })
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Shape raw log lines into Go console entries
/// `{time, level, line}`. Recognizes tracing-fmt lines
/// (`<rfc3339> LEVEL target: msg`), Go-rendered lines
/// (`INF [tag] msg`), and JSON lines; anything else is an
/// info entry stamped `fallback_time`.
pub fn console_entries_from_lines(lines: &[String], fallback_time: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut last_time = fallback_time.to_string();
    for raw_line in lines {
        let line = strip_ansi(raw_line);
        let line = line.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) {
            let text = |keys: &[&str]| {
                keys.iter()
                    .find_map(|key| obj.get(*key).and_then(Value::as_str))
                    .unwrap_or_default()
                    .to_string()
            };
            let time = text(&["time", "timestamp", "ts"]);
            if !time.is_empty() {
                last_time = time;
            }
            out.push(json!({
                "time": last_time,
                "level": normalize_console_level(&text(&["level"])),
                "line": text(&["line", "message", "msg"]),
            }));
            continue;
        }
        let mut parts = line.splitn(3, char::is_whitespace);
        let first = parts.next().unwrap_or_default();
        // Go-rendered: `INF [tag] msg`.
        if matches!(first, "DBG" | "INF" | "WRN" | "ERR") {
            out.push(json!({
                "time": last_time,
                "level": normalize_console_level(first),
                "line": line,
            }));
            continue;
        }
        // tracing-fmt: `<timestamp> LEVEL target: msg`
        // (level may be padded, producing empty splits).
        let rest = line[first.len()..].trim_start();
        let level_token = rest.split_whitespace().next().unwrap_or_default();
        if first.contains('T')
            && first.chars().next().is_some_and(|ch| ch.is_ascii_digit())
            && matches!(level_token, "DEBUG" | "INFO" | "WARN" | "ERROR" | "TRACE")
        {
            last_time = first.to_string();
            let message = rest[level_token.len()..].trim_start();
            out.push(json!({
                "time": last_time,
                "level": normalize_console_level(level_token),
                "line": message,
            }));
            continue;
        }
        out.push(json!({
            "time": last_time,
            "level": "info",
            "line": line,
        }));
    }
    out
}

/// Read the last `limit` lines of the daemon log file
/// (tail window 512KiB, as `/bansos-go/logs`). A missing
/// or unreadable file is an empty tail, not an error
/// (Go's tail endpoint treats missing as empty).
pub fn console_log_tail(log_path: &Path, limit: usize) -> Vec<String> {
    let limit = if limit == 0 { 200 } else { limit.min(1000) };
    let Ok(mut file) = std::fs::File::open(log_path) else {
        return Vec::new();
    };
    let Ok(metadata) = file.metadata() else {
        return Vec::new();
    };
    let window = 512 * 1024_u64;
    let start = metadata.len().saturating_sub(window);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // partial first line of the window
    }
    if lines.len() > limit {
        lines.drain(..lines.len() - limit);
    }
    lines
}

/// `GET /api/translator/console-logs`: `{success: true,
/// logs: [entries]}` tailing `<data_dir>/9router-rs.log`.
pub fn console_logs_view(log_path: &Path, limit: usize, now_ms: i64) -> Value {
    let lines = console_log_tail(log_path, limit);
    let entries = console_entries_from_lines(&lines, &format_rfc3339(now_ms));
    json!({ "success": true, "logs": entries })
}

/// SSE init frame for `GET /api/translator/console-logs/
/// stream`; Go sends it only when the buffer is nonempty.
/// The parent owns the transport (line/clear frames and
/// the 25s ping are its wiring).
pub fn console_stream_init_frame(entries: &[Value]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    Some(format!(
        "data: {}\n\n",
        json!({ "type": "init", "entries": entries })
    ))
}

/// SSE line frame for one new console entry.
pub fn console_stream_line_frame(entry: &Value) -> String {
    format!("data: {}\n\n", json!({ "type": "line", "entry": entry }))
}

/// SSE clear frame (console buffer cleared).
pub fn console_stream_clear_frame() -> String {
    format!("data: {}\n\n", json!({ "type": "clear" }))
}

// ---------- model breakers ----------

/// `GET /api/model-breakers`: `{models: [...]}` from the
/// failover cooldown snapshot (`Cooldowns::snapshot`).
/// Only actively cooling models appear (empty when none);
/// provider is the catalog lane, `unknown` for ids the
/// catalog no longer carries. Sorted by provider, model.
pub fn model_breakers_view(
    cooldowns: &[(String, i64)],
    catalog: &[ModelDef],
    now_ms: i64,
) -> Value {
    let mut models: Vec<Value> = cooldowns
        .iter()
        .filter(|(_, until)| *until > now_ms)
        .map(|(key, until)| {
            // Canonical cooldown key `provider/model` (F1);
            // bare legacy keys resolve via catalog.
            let (provider, id) = match key.split_once('/') {
                Some((provider, rest))
                    if LANES
                        .iter()
                        .any(|(_, canonical, ..)| *canonical == provider) =>
                {
                    (provider, rest)
                }
                _ => (
                    resolve_model(catalog, key)
                        .and_then(|model| {
                            LANES
                                .iter()
                                .find(|(source, ..)| *source == model.source)
                                .map(|(_, canonical, _, _)| *canonical)
                        })
                        .unwrap_or("unknown"),
                    key.as_str(),
                ),
            };
            json!({
                "provider": provider,
                "model": id,
                "state": "cooling",
                "failures": 0,
                "cooldowns": 1,
                "retryAfterMs": until - now_ms,
            })
        })
        .collect();
    models.sort_by(|a, b| {
        (a["provider"].as_str(), a["model"].as_str())
            .cmp(&(b["provider"].as_str(), b["model"].as_str()))
    });
    json!({ "models": models })
}

#[cfg(test)]
mod tests {
    use super::*;
    use router_providers::zen_catalog::zen_seed_models;

    fn kilo_model(id: &str) -> ModelDef {
        ModelDef {
            id: id.to_string(),
            name: id.to_string(),
            source: "kilo".to_string(),
            reasoning: true,
            context_window: 200_000,
            max_tokens: 8_192,
            input: vec!["text".to_string(), "image".to_string()],
            ..ModelDef::default()
        }
    }

    fn catalog() -> Vec<ModelDef> {
        let mut catalog = zen_seed_models();
        catalog.push(kilo_model("anthropic/claude-sonnet-4-20250514"));
        catalog.push(kilo_model("kilo-auto/free"));
        catalog
    }

    fn raw(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    fn combo(name: &str, models: &[&str]) -> Combo {
        Combo {
            name: name.to_string(),
            models: models.iter().map(|model| (*model).to_string()).collect(),
        }
    }

    #[test]
    fn inventory_groups_zen_seed_and_kilo() {
        let view = inventory_view(
            &catalog(),
            &[combo("fast", &["iceman-free"])],
            &raw(json!({})),
        );
        let providers = view["providers"].as_array().expect("providers");
        assert_eq!(providers.len(), 3);
        assert_eq!(providers[0]["id"], "combos");
        assert_eq!(providers[0]["kind"], "combos");
        assert_eq!(providers[1]["provider"], "oc");
        assert_eq!(providers[1]["id"], "opencode");
        assert_eq!(providers[1]["label"], "OpenCode Free");
        assert_eq!(providers[1]["connected"], true);
        assert_eq!(providers[1]["active"], true);
        assert_eq!(providers[2]["provider"], "kc");
        assert_eq!(providers[2]["id"], "kilocode");
        let zen_models = providers[1]["models"].as_array().expect("zen models");
        assert_eq!(zen_models.len(), zen_seed_models().len());
        assert!(zen_models.iter().all(|entry| entry["custom"] == false));
        let kilo_models = providers[2]["models"].as_array().expect("kilo models");
        assert_eq!(kilo_models.len(), 2);
        assert_eq!(kilo_models[0]["id"], "anthropic/claude-sonnet-4-20250514");
    }

    #[test]
    fn inventory_marks_and_keeps_disabled_ids() {
        let config = raw(json!({
            "disabledModels": {
                "oc": ["iceman-free", "gone-model"],
                "combos": ["fast"],
            },
        }));
        let view = inventory_view(&catalog(), &[combo("fast", &["iceman-free"])], &config);
        let providers = view["providers"].as_array().expect("providers");
        assert_eq!(providers[0]["models"][0]["disabled"], true);
        let zen_models = providers[1]["models"].as_array().expect("zen models");
        let iceman = zen_models
            .iter()
            .find(|entry| entry["id"] == "iceman-free")
            .expect("iceman");
        assert_eq!(iceman["disabled"], true);
        assert!(
            zen_models
                .iter()
                .any(|entry| entry["id"] == "gone-model" && entry["disabled"] == true),
            "disabled-but-absent id kept"
        );
    }

    #[test]
    fn routable_includes_combos_and_excludes_disabled() {
        let config = raw(json!({
            "disabledModels": { "opencode": ["iceman-free"] },
        }));
        let view = routable_view(&catalog(), &[combo("fast", &["hy4-flash-free"])], &config);
        let models: Vec<&str> = view["models"]
            .as_array()
            .expect("models")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(models.first(), Some(&"combo/fast"));
        assert!(!models.contains(&"iceman-free"));
        assert!(models.contains(&"kilo-auto/free"));
    }

    #[test]
    fn models_list_envelope_and_combo_limits() {
        let view = models_list_view(
            &catalog(),
            &[combo("fast", &["iceman-free", "kilo-auto/free"])],
            &raw(json!({})),
            &UserPricing::empty(),
            &SyncedPricing::empty(),
        );
        assert_eq!(view["object"], "list");
        assert_eq!(view["mode"], "all");
        assert_eq!(view["connections"], 2);
        assert_eq!(view["data"], view["models"]);
        let data = view["data"].as_array().expect("data");
        assert_eq!(data[0]["id"], "combo/fast");
        assert_eq!(data[0]["owned_by"], "combo");
        // Narrowest leaf: kilo 200k/8192 beats iceman 262k.
        assert_eq!(data[0]["context_length"], 200_000);
        assert_eq!(data[0]["max_completion_tokens"], 8_192);
        let kilo = data
            .iter()
            .find(|entry| entry["id"] == "kilo-auto/free")
            .expect("kilo entry");
        assert_eq!(kilo["owned_by"], "kilo");
        assert_eq!(kilo["capabilities"]["vision"], true);
        assert_eq!(kilo["capabilities"]["contextWindow"], 200_000);
        assert_eq!(kilo["thinking_levels"], json!(REASONING_LEVELS));
    }

    #[test]
    fn models_list_synced_modalities_limits_overlay() {
        let synced = SyncedPricing::parse_models_dev(
            br#"{
              "opencode": {"models": {"zen-x": {
                "modalities": {"input": ["image", "pdf", "video"]},
                "limit": {"context": 333000, "output": 22222}}}},
              "kilo": {"models": {"kilo-x": {
                "modalities": {"input": ["audio"]},
                "limit": {"context": 444000, "output": 11111}}}}
            }"#,
            0,
        )
        .expect("synced");
        let catalog = vec![
            ModelDef {
                id: "zen-x".to_string(),
                name: "zen-x".to_string(),
                source: "zen".to_string(),
                ..ModelDef::default()
            },
            ModelDef {
                id: "kilo-x".to_string(),
                name: "kilo-x".to_string(),
                source: "kilo".to_string(),
                ..ModelDef::default()
            },
        ];
        let view = models_list_view(
            &catalog,
            &[combo("both", &["zen-x", "kilo-x"])],
            &raw(json!({})),
            &UserPricing::empty(),
            &synced,
        );
        let data = view["data"].as_array().expect("data");
        let zen = data.iter().find(|e| e["id"] == "zen-x").expect("zen");
        // Modalities turn on; unset limits fill from synced.
        assert_eq!(zen["capabilities"]["vision"], true);
        assert_eq!(zen["capabilities"]["pdf"], true);
        assert_eq!(zen["capabilities"]["videoInput"], true);
        assert_eq!(zen["capabilities"]["audioInput"], false);
        assert_eq!(zen["context_length"], 333_000);
        assert_eq!(zen["max_completion_tokens"], 22_222);
        let kilo = data.iter().find(|e| e["id"] == "kilo-x").expect("kilo");
        // Kilo keying gap: kilocode never reaches kilo rows,
        // so defaults stand and audio stays off.
        assert_eq!(kilo["capabilities"]["audioInput"], false);
        assert_eq!(kilo["context_length"], DEFAULT_CONTEXT_WINDOW);
        assert_eq!(kilo["max_completion_tokens"], DEFAULT_MAX_OUTPUT);
        // Combo folds per-leaf overlay, narrowest leaf wins.
        let combo = &data[0];
        assert_eq!(combo["id"], "combo/both");
        assert_eq!(combo["capabilities"]["pdf"], true);
        assert_eq!(combo["context_length"], DEFAULT_CONTEXT_WINDOW);
    }

    #[test]
    fn disabled_and_alias_from_config() {
        let config = raw(json!({
            "disabledModels": { "oc": ["iceman-free"] },
            "modelAliases": { "bp": "\"oc/iceman-free\"", "raw": "kc/kilo-auto/free" },
        }));
        assert_eq!(disabled_view(&config), json!({ "oc": ["iceman-free"] }));
        assert_eq!(
            alias_view(&config),
            json!({ "aliases": { "bp": "oc/iceman-free", "raw": "kc/kilo-auto/free" } })
        );
        assert_eq!(disabled_view(&raw(json!({}))), json!({}));
        assert_eq!(alias_view(&raw(json!({}))), json!({ "aliases": {} }));
        assert_eq!(custom_view(&raw(json!({}))), json!({ "models": [] }));
    }

    #[test]
    fn deprecations_filter_and_drop_bad_rows() {
        let config = raw(json!({
            "modelDeprecations": {
                "opencode/gone": { "provider": "opencode", "model": "gone", "status": "gone" },
                "kilocode/old": { "provider": "kilocode", "model": "old", "status": "retired", "message": "410" },
                "bad": { "provider": "", "model": "", "status": "gone" },
            },
        }));
        let all = deprecations_view(&config, "");
        assert_eq!(all["provider"], "");
        assert_eq!(all["deprecations"].as_object().expect("rows").len(), 2);
        let filtered = deprecations_view(&config, " kilocode ");
        assert_eq!(filtered["provider"], "kilocode");
        assert_eq!(filtered["deprecations"].as_object().expect("rows").len(), 1);
        assert_eq!(filtered["deprecations"]["kilocode/old"]["message"], "410");
    }

    #[test]
    fn health_default_shape_and_clamps() {
        let view = health_view(&raw(json!({})));
        assert_eq!(
            view,
            json!({
                "config": {
                    "enabled": false,
                    "intervalMin": 60,
                    "threshold": 3,
                    "scope": "history",
                    "autoEnable": false,
                },
                "audit": [],
                "failures": {},
            })
        );
        let clamped = health_view(&raw(json!({
            "modelHealth": {
                "enabled": true,
                "intervalMin": 9999,
                "threshold": 1,
                "scope": "bogus",
                "autoEnable": true,
            },
            "modelHealth.failures": {
                "oc/m1": { "count": -2, "lastError": "boom", "everProbed": true },
                "bad": "not-json",
            },
        })));
        assert_eq!(clamped["config"]["intervalMin"], 60);
        assert_eq!(clamped["config"]["threshold"], 3);
        assert_eq!(clamped["config"]["scope"], "history");
        assert_eq!(clamped["failures"]["oc/m1"]["count"], 0);
        assert_eq!(clamped["failures"]["oc/m1"]["lastError"], "boom");
        assert_eq!(clamped["failures"]["bad"]["count"], 0);
        assert_eq!(clamped["failures"]["bad"]["disabledByScheduler"], false);
    }

    #[test]
    fn caps_opencode_kilocode_and_unknown() {
        let catalog = catalog();
        let (status, view) = caps_view(
            &catalog,
            &raw(json!({})),
            "opencode",
            &SyncedPricing::empty(),
        );
        assert_eq!(status, 200);
        assert_eq!(view["provider"], "opencode");
        let iceman = &view["caps"]["iceman-free"];
        assert_eq!(iceman["reasoning"], true);
        assert_eq!(iceman["contextWindow"], 262_144);
        assert_eq!(iceman["free"], true);
        assert_eq!(iceman["thinkingLevels"], json!(REASONING_LEVELS));

        let (status, view) = caps_view(&catalog, &raw(json!({})), "kc", &SyncedPricing::empty());
        assert_eq!(status, 200);
        assert_eq!(view["provider"], "kilocode");
        assert_eq!(view["caps"]["kilo-auto/free"]["vision"], true);

        let (status, view) = caps_view(&catalog, &raw(json!({})), "", &SyncedPricing::empty());
        assert_eq!(status, 400);
        assert_eq!(view["error"]["message"], "provider is required");

        let (status, view) = caps_view(
            &catalog,
            &raw(json!({})),
            "unknown-zz",
            &SyncedPricing::empty(),
        );
        assert_eq!(status, 404);
        assert_eq!(view["error"]["code"], "model_not_found");

        let (status, view) = caps_view(
            &catalog,
            &raw(json!({})),
            "openai-compatible-x",
            &SyncedPricing::empty(),
        );
        assert_eq!(status, 200);
        assert_eq!(view["caps"], json!({}));
    }

    #[test]
    fn caps_meta_synced_snapshot_fill_only() {
        let synced = SyncedPricing::parse_models_dev(
            br#"{
              "opencode": {"models": {
                "zen-x": {"modalities": {"input": ["image", "audio"]},
                          "limit": {"context": 333000, "output": 22222}},
                "own-x": {"modalities": {"input": ["image"]},
                          "limit": {"context": 999000, "output": 9999}}}},
              "kilo": {"models": {"kilo-x": {
                "modalities": {"input": ["image", "audio"]},
                "limit": {"context": 444000, "output": 11111}}}}
            }"#,
            0,
        )
        .expect("synced");
        let row = |id: &str, source: &str, context: i64, output: i64| ModelDef {
            id: id.to_string(),
            name: id.to_string(),
            source: source.to_string(),
            context_window: context,
            max_tokens: output,
            ..ModelDef::default()
        };
        let catalog = vec![
            row("zen-x", "zen", 0, 0),
            row("own-x", "zen", 262_144, 8_192),
            row("kilo-x", "kilo", 0, 0),
        ];
        // Caps: synced fills unset, own wins, Kilo gap.
        let (status, view) = caps_view(&catalog, &raw(json!({})), "opencode", &synced);
        assert_eq!(status, 200);
        assert_eq!(view["caps"]["zen-x"]["vision"], true);
        assert_eq!(view["caps"]["zen-x"]["contextWindow"], 333_000);
        assert_eq!(view["caps"]["zen-x"]["maxOutput"], 22_222);
        assert_eq!(view["caps"]["own-x"]["contextWindow"], 262_144);
        assert_eq!(view["caps"]["own-x"]["maxOutput"], 8_192);
        let (_, view) = caps_view(&catalog, &raw(json!({})), "kc", &synced);
        assert_eq!(view["caps"]["kilo-x"]["vision"], false);
        assert_eq!(
            view["caps"]["kilo-x"]["contextWindow"],
            DEFAULT_CONTEXT_WINDOW
        );
        // Operator override still wins over synced.
        let config = raw(json!({
            "modelCapsOverrides": {"opencode": {"zen-x": {"contextWindow": 111_000}}},
        }));
        let (_, view) = caps_view(&catalog, &config, "opencode", &synced);
        assert_eq!(view["caps"]["zen-x"]["contextWindow"], 111_000);
        // Meta: vision/audio turn on, context fill-only,
        // no default when nothing declares a window.
        let view = meta_view(&catalog, &raw(json!({})), &synced);
        assert_eq!(view["meta"]["oc|zen-x"]["vision"], true);
        assert_eq!(view["meta"]["oc|zen-x"]["audioInput"], true);
        assert_eq!(view["meta"]["oc|zen-x"]["contextWindow"], 333_000);
        assert_eq!(view["meta"]["oc|own-x"]["contextWindow"], 262_144);
        assert_eq!(view["meta"]["kc|kilo-x"]["vision"], false);
        assert_eq!(view["meta"]["kc|kilo-x"]["contextWindow"], 0);
        // No cache: defaults unchanged.
        let empty = SyncedPricing::empty();
        let (_, view) = caps_view(&catalog, &raw(json!({})), "opencode", &empty);
        assert_eq!(view["caps"]["zen-x"]["vision"], false);
        assert_eq!(
            view["caps"]["zen-x"]["contextWindow"],
            DEFAULT_CONTEXT_WINDOW
        );
        let view = meta_view(&catalog, &raw(json!({})), &empty);
        assert_eq!(view["meta"]["oc|zen-x"]["contextWindow"], 0);
        // /v1/models helper agrees with the list overlay.
        let (caps, context, output) = model_capabilities_value(&catalog[0], &synced);
        assert_eq!(caps["vision"], true);
        assert_eq!(caps["audioInput"], true);
        assert_eq!(context, 333_000);
        assert_eq!(output, 22_222);
    }

    #[test]
    fn route_check_verdicts() {
        let catalog = catalog();
        let combos = [combo("fast", &["kc/kilo-auto/free"]), combo("empty", &[])];
        let config = raw(json!({
            "modelAliases": { "bp": "\"oc/iceman-free\"" },
        }));
        let check = |id: &str| route_check_view(&catalog, &combos, &config, id);
        assert_eq!(check("").0, 400);
        assert_eq!(
            check("oc/iceman-free").1,
            json!({ "routable": true, "provider": "opencode" })
        );
        assert_eq!(
            check("iceman-free").1,
            json!({ "routable": true, "provider": "opencode" })
        );
        assert_eq!(
            check("bp").1,
            json!({ "routable": true, "provider": "opencode" })
        );
        assert_eq!(
            check("combo/fast").1,
            json!({ "routable": true, "provider": "kilocode" })
        );
        assert_eq!(
            check("fast").1,
            json!({ "routable": true, "provider": "kilocode" })
        );
        assert_eq!(
            check("claude/sonnet").1,
            json!({
                "routable": false,
                "provider": "claude",
                "reason": "no_active_connection",
            })
        );
        assert_eq!(
            check("unknown/model").1,
            json!({ "routable": false, "provider": "unknown", "reason": "unresolved" })
        );
        assert_eq!(
            check("oc/no-such-model").1,
            json!({ "routable": false, "provider": "opencode", "reason": "unresolved" })
        );
        assert_eq!(
            check("empty").1,
            json!({ "routable": false, "reason": "unresolved" })
        );
    }

    #[test]
    fn meta_keys_both_spellings() {
        let view = meta_view(&catalog(), &raw(json!({})), &SyncedPricing::empty());
        let meta = view["meta"].as_object().expect("meta");
        assert!(meta.contains_key("opencode|iceman-free"));
        assert!(meta.contains_key("oc|iceman-free"));
        assert!(meta.contains_key("kilocode|kilo-auto/free"));
        assert!(meta.contains_key("kc|kilo-auto/free"));
        assert_eq!(meta["oc|iceman-free"]["provider"], "opencode");
        assert_eq!(meta["oc|iceman-free"]["samples"], 0);
        assert_eq!(meta["kc|kilo-auto/free"]["vision"], true);
    }

    #[test]
    fn console_tail_seeded_and_missing_file() {
        let dir =
            std::env::temp_dir().join(format!("9router-rs-console-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("9router-rs.log");
        std::fs::write(
            &path,
            "2026-12-22T13:57:23.123Z  INFO router: listening\n\
             2026-12-22T13:57:24.123Z  WARN router: slow upstream\n\
             plain line\n",
        )
        .expect("seed log");
        let view = console_logs_view(&path, 200, 0);
        assert_eq!(view["success"], true);
        let logs = view["logs"].as_array().expect("logs");
        assert_eq!(logs.len(), 3);
        assert_eq!(logs[0]["level"], "info");
        assert_eq!(logs[0]["time"], "2026-12-22T13:57:23.123Z");
        assert_eq!(logs[0]["line"], "router: listening");
        assert_eq!(logs[1]["level"], "warn");
        assert_eq!(logs[2]["level"], "info");
        assert_eq!(logs[2]["line"], "plain line");

        let missing = console_logs_view(&dir.join("absent.log"), 200, 0);
        assert_eq!(missing, json!({ "success": true, "logs": [] }));
        assert_eq!(
            console_level_view(" WARN "),
            json!({ "success": true, "level": "warn" })
        );
        assert_eq!(console_level_view("bogus")["level"], "info");
        assert!(console_stream_init_frame(&[]).is_none());
        let frame = console_stream_init_frame(logs).expect("init frame");
        assert!(frame.starts_with("data: {"));
        assert!(frame.contains("\"type\":\"init\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn breakers_empty_and_active_cooldown() {
        let catalog = catalog();
        assert_eq!(
            model_breakers_view(&[], &catalog, 1_000),
            json!({ "models": [] })
        );
        let view = model_breakers_view(
            &[
                ("iceman-free".to_string(), 61_000),
                ("kilo-auto/free".to_string(), 500),
            ],
            &catalog,
            1_000,
        );
        let models = view["models"].as_array().expect("models");
        assert_eq!(models.len(), 1, "expired cooldown filtered");
        assert_eq!(models[0]["provider"], "opencode");
        assert_eq!(models[0]["model"], "iceman-free");
        assert_eq!(models[0]["state"], "cooling");
        assert_eq!(models[0]["retryAfterMs"], 60_000);
    }
}
