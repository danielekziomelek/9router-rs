//! models.dev synced catalog: pricing, modalities, and token
//! limits — parse, cache shape, and lookup keying.
//!
//! Ported from 9router-go `internal/providers/catalog_sync.go`
//! and `aliases.go` at pin `82f140b`, three-way checked
//! against decolua/9router `src/lib/modelCatalog/sync.js` +
//! `open-sse/providers/catalogOverride.js` at pin `44e0aa4`.
//! Modalities key `"<provider>:<base>"` under every alias
//! spelling (Go/JS agree gateways disagree, so no bare-model
//! stacking at write time; a bare key a foreign writer left
//! still resolves at read time, as in Go). Limits key by raw
//! provider id -> base id (Go; JS stores only deltas against
//! its registry tables with a 10% tolerance — not ported,
//! the Go full-limit shape is the shipped cache contract).
//! A foreign cache section this port cannot parse typed is
//! still preserved verbatim as raw JSON across rewrites,
//! never clobbered with empty maps. The source is
//! <https://models.dev/api.json> (MIT; Go/JS MIT).
//!
//! Keying consequence, stated plainly: pricing seeds
//! canonicalize `zen`/`oc` to `opencode`, so the Zen lane
//! resolves models.dev `opencode` rows; `kilo`/`kc`
//! canonicalize to `kilocode`, which has no models.dev
//! mapping (only `kilo-gateway` maps to `kilo`), so the
//! synced layer never prices the Kilo lane — static tables
//! and the user overlay do. That is Go's keying gap,
//! preserved exact, not synced coverage of both lanes.
//!
//! Parse memory is bounded by borrowed raw slices
//! (`serde_json` `RawValue`): no whole-body DOM. Measured
//! 2026-12-23 on the live body (7,428,740 bytes, 330
//! providers, 12,984 rows): the previous DOM parse peaked
//! at 95.1MiB RSS (~13x body) and 558.6MiB on a 48MiB
//! scaled body under the 50MiB cap — too much for an
//! entry-level phone; the raw-slice parse peaks near
//! body + price map (re-measured figures in
//! `docs/PORTING.md`).
//!
//! Deliberate divergences, recorded in `docs/PORTING.md`:
//!
//! - Per-row lenient parse: a malformed, negative, or
//!   missing-input/output price row is dropped and counted in
//!   [`SyncedPricing::malformed`]; Go fails the whole sync on
//!   a type error and passes negative rates through. The same
//!   leniency covers a malformed `modalities`/`limit` object
//!   (that aspect drops and counts; the row's other aspects
//!   still land). A whole-body bad JSON still errors,
//!   retaining the old snapshot (the server layer owns that
//!   decision).
//! - Deterministic order: providers/models are visited in
//!   document order (first-seen dedupe per provider+base,
//!   later provider wins a key collision) and reverse-alias
//!   keys are emitted in table order; Go iterates maps, so
//!   both are nondeterministic there.
//! - The cache persists `etag` (JS-like; Go loses it on
//!   restart) plus `lastError`/`malformed` extras Go/JS
//!   loaders ignore, so `doctor` can label source, staleness,
//!   rows, dropped rows, and the last sync error. Go/JS have
//!   no per-price source labelling; the doctor line is the
//!   labelling addition, prices themselves stay unlabelled.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Map, Value, value::RawValue};

use super::{LongContextPricing, ModelPricing};

/// Go `ProviderAliases` (9router id -> models.dev id),
/// sorted for deterministic reverse expansion.
const PROVIDER_ALIASES: &[(&str, &str)] = &[
    ("claude", "anthropic"),
    ("cloudflare-ai", "cloudflare-workers-ai"),
    ("codex", "openai"),
    ("doubao", "volcengine"),
    ("gemini", "google"),
    ("github", "github-copilot"),
    ("glm", "zai"),
    ("glm-cn", "zhipuai"),
    ("hunyuan", "tencent"),
    ("kilo-gateway", "kilo"),
    ("kimi", "moonshotai"),
    ("kimi-cn", "moonshotai-cn"),
    ("openai-compatible-chat-opencode-free-bridge", "opencode"),
    ("opencode-acp", "opencode"),
    ("qwen", "alibaba"),
    ("qwen-cn", "alibaba-cn"),
    ("together", "togetherai"),
    ("zcode", "zai-coding-plan"),
    ("zhipu", "zhipuai"),
];

/// Go `ProviderAliasMap` (short alias -> canonical id),
/// sorted for deterministic reverse expansion.
const PROVIDER_ALIAS_MAP: &[(&str, &str)] = &[
    ("aai", "assemblyai"),
    ("af", "api-airforce"),
    ("ag", "antigravity"),
    ("agcpy", "agy-acp"),
    ("agnes-ai", "agnes"),
    ("ali", "alicode"),
    ("ali-tp", "alitp-intl"),
    ("alii", "alicode-intl"),
    ("alitp", "alitp-intl"),
    ("ant", "anthropic"),
    ("ark", "volcengine-ark"),
    ("atmo", "atmorouter"),
    ("atria-asi", "atria"),
    ("au", "autoclaw"),
    ("aws-bedrock", "bedrock"),
    ("az", "azure"),
    ("b-ai", "bai"),
    ("bb", "blackbox"),
    ("bedrock-grok", "bedrock-xai"),
    ("bfl", "black-forest-labs"),
    ("bm", "bluesminds"),
    ("bpm", "byteplus"),
    ("br", "bedrock"),
    ("brave", "brave-search"),
    ("brx", "bedrock-xai"),
    ("bzl", "bazaarlink"),
    ("cb", "cerebras"),
    ("cbai", "codebuddy-intl"),
    ("cbcn", "codebuddy-cn"),
    ("cc", "claude"),
    ("cd", "codebuddy-cn"),
    ("cf", "cloudflare-ai"),
    ("cgt", "chatgpt"),
    ("ch", "chutes"),
    ("chatgpt-plan", "chatgpt"),
    ("cl", "cline"),
    ("cmc", "commandcode"),
    ("cmc-go", "commandcode-go"),
    ("cmc-goat", "commandcode-goat"),
    ("cp", "clinepass"),
    ("cu", "cursor"),
    ("cx", "codex"),
    ("dahl-inference", "dahl"),
    ("dg", "deepgram"),
    ("dr", "deeprelay"),
    ("drex", "nace"),
    ("ds", "deepseek"),
    ("ds-web", "deepseek-web"),
    ("dv", "devin-cli"),
    ("dx", "daoxe"),
    ("el", "elevenlabs"),
    ("fal", "fal-ai"),
    ("fb", "freebuff"),
    ("fish", "fish-audio"),
    ("fl", "featherless"),
    ("fp", "free-pi"),
    ("freepi", "free-pi"),
    ("fw", "fireworks"),
    ("gaip", "google-ai-plan"),
    ("gb", "grok-cli"),
    ("gc", "gemini-cli"),
    ("gcli", "grok-cli"),
    ("gh", "github"),
    ("gl", "gitlab"),
    ("glmcn", "glm-cn"),
    ("gpse", "google-pse"),
    ("gq", "groq"),
    ("grok-build", "grok-cli"),
    ("gw", "grok-web"),
    ("gweb", "gemini-web"),
    ("hc", "hcnsec"),
    ("hf", "huggingface"),
    ("hunyuan", "tencent"),
    ("hyp", "hyperbolic"),
    ("if", "iflow"),
    ("jina", "jina-ai"),
    ("kc", "kilocode"),
    ("kgw", "kilo-gateway"),
    ("ki", "kenari"),
    ("km", "kimi"),
    ("kr", "kiro"),
    ("marscode", "trae"),
    ("meta-model-api", "muse"),
    ("mimo", "xiaomi-mimo"),
    ("mm", "minimax"),
    ("mmc", "minimax-code"),
    ("mmf", "mimo-free"),
    ("mmg", "minimax-code-global"),
    ("muse-ai", "muse"),
    ("muse-code", "muse"),
    ("muse-subscription", "muse"),
    ("nb", "nanobanana"),
    ("ne", "nebius"),
    ("nous-portal", "nous"),
    ("nous-research", "nous"),
    ("ns", "nous"),
    ("nv", "nvidia"),
    ("oa", "openai"),
    ("oad", "openadapter"),
    ("oc", "opencode"),
    ("ocacp", "opencode-acp"),
    ("ocg", "opencode-go"),
    ("ocz", "opencode-zen"),
    ("od", "opendesign"),
    ("or", "openrouter"),
    ("orca", "orcarouter"),
    ("pa", "perplexity-agent"),
    ("polly", "aws-polly"),
    ("pplx", "perplexity"),
    ("pplx-agent", "perplexity-agent"),
    ("pplx-responses", "perplexity-agent"),
    ("ps", "poolside"),
    ("pw", "perplexity-web"),
    ("qc", "qwencloud"),
    ("qctp", "qwencloud"),
    ("qd", "qoder"),
    ("qdcn", "qoder-cn"),
    ("qdteam", "qoder-team"),
    ("qianfan", "baidu"),
    ("qwen-cloud", "qwencloud"),
    ("rc", "runcrate"),
    ("runway", "runwayml"),
    ("samba", "sambanova"),
    ("siwc", "chatgpt"),
    ("sp", "sumopod"),
    ("stability", "stability-ai"),
    ("syn", "synthetic"),
    ("synthetic-new", "synthetic"),
    ("systemone", "v1m"),
    ("tencent-workbuddy", "workbuddy"),
    ("tg", "together"),
    ("th", "tokenharbor"),
    ("thh", "tokenharbor"),
    ("totu", "totu-ai"),
    ("tr", "tokenrouter"),
    ("uc", "uc-web"),
    ("vali", "volcengine-ark"),
    ("veo-free", "veoaifree-web"),
    ("vercel", "vercel-ai-gateway"),
    ("vn", "venice"),
    ("voyage", "voyage-ai"),
    ("vx", "vertex"),
    ("vxp", "vertex-partner"),
    ("wb", "workbuddy"),
    ("work-buddy", "workbuddy"),
    ("ws", "windsurf"),
    ("xmtp", "xiaomi-tokenplan"),
    ("xq", "xquik"),
    ("zd", "zed"),
];

/// A JSON object as ordered borrowed raw slices: document
/// order preserved (first-seen dedupe, later-provider-wins
/// collisions), no DOM materialized for unread sections.
struct RawObject<'a>(Vec<(String, &'a RawValue)>);

impl<'a> RawObject<'a> {
    fn get(&self, key: &str) -> Option<&'a RawValue> {
        // Last duplicate key wins, as a `Value` parse would.
        self.0
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, raw)| *raw)
    }
}

impl<'de> serde::Deserialize<'de> for RawObject<'de> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct RawObjectVisitor;
        impl<'de> serde::de::Visitor<'de> for RawObjectVisitor {
            type Value = RawObject<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A>(self, mut access: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut entries: Vec<(String, &RawValue)> =
                    Vec::with_capacity(access.size_hint().unwrap_or(0));
                let mut index: std::collections::HashMap<String, usize> =
                    std::collections::HashMap::new();
                while let Some((key, raw)) = access.next_entry::<String, &RawValue>()? {
                    // Duplicate key: last value wins at the
                    // first position, as a `Value` parse.
                    if let Some(&at) = index.get(&key) {
                        entries[at].1 = raw;
                    } else {
                        index.insert(key.clone(), entries.len());
                        entries.push((key, raw));
                    }
                }
                Ok(RawObject(entries))
            }
        }
        deserializer.deserialize_map(RawObjectVisitor)
    }
}

/// One synced long-context tier (Go
/// `SyncedLongContextPricing`): absent rates stay `None` so
/// an explicit zero survives the cache round-trip.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SyncedLongContext {
    pub threshold: i64,
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cached: Option<f64>,
    pub reasoning: Option<f64>,
    pub cache_creation: Option<f64>,
}

/// One synced price row (Go `SyncedModelPricing`), USD per
/// 1M tokens. Rows only enter the map with both `input` and
/// `output` present (explicit zero included).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SyncedPrice {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cached: Option<f64>,
    pub reasoning: Option<f64>,
    pub cache_creation: Option<f64>,
    pub long_context: Option<SyncedLongContext>,
}

impl SyncedPrice {
    /// Go `syncedPricingToModel`: absent rates become zero
    /// (the cost formula's fallback signal); a tier needs a
    /// positive threshold and both rates to publish.
    #[must_use]
    pub fn to_model_pricing(&self) -> ModelPricing {
        let mut out = ModelPricing {
            input_per_1m: self.input.unwrap_or(0.0),
            output_per_1m: self.output.unwrap_or(0.0),
            cached_per_1m: self.cached.unwrap_or(0.0),
            reasoning_per_1m: self.reasoning.unwrap_or(0.0),
            cache_creation_per_1m: self.cache_creation.unwrap_or(0.0),
            long_context: None,
        };
        if let Some(tier) = self.long_context
            && tier.threshold > 0
            && let (Some(input), Some(output)) = (tier.input, tier.output)
        {
            out.long_context = Some(LongContextPricing {
                threshold: tier.threshold,
                input_per_1m: input,
                output_per_1m: output,
                cached_per_1m: tier.cached.unwrap_or(0.0),
                reasoning_per_1m: tier.reasoning.unwrap_or(0.0),
                cache_creation_per_1m: tier.cache_creation.unwrap_or(0.0),
            });
        }
        out
    }
}

/// Synced input modalities for one provider/model (Go
/// `SyncedModelModalities`): only ever turns a capability
/// on, never off (Go/JS overlay rule).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)] // mirrors Go SyncedModelModalities flags
pub struct SyncedModalities {
    pub vision: bool,
    pub pdf: bool,
    pub audio_input: bool,
    pub video_input: bool,
}

impl SyncedModalities {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Synced token limits for one provider/model (Go
/// `SyncedModelLimits`); zero means undeclared for that
/// side and never fills a gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncedLimits {
    pub context_window: i64,
    pub max_output: i64,
}

/// The synced catalog snapshot: prices and modalities keyed
/// `"<provider>:<base>"` (plus bare-model fallback keys a
/// foreign writer may have left), limits keyed by raw
/// provider id -> base id, when it synced, and how many
/// rows/aspects the parse dropped as malformed.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SyncedPricing {
    pub prices: BTreeMap<String, SyncedPrice>,
    pub modalities: BTreeMap<String, SyncedModalities>,
    pub limits: BTreeMap<String, BTreeMap<String, SyncedLimits>>,
    pub synced_at_ms: Option<i64>,
    pub malformed: usize,
}

impl SyncedPricing {
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Shared empty snapshot (translator seeds, fallbacks).
    #[must_use]
    pub fn empty_arc() -> Arc<Self> {
        Arc::new(Self::empty())
    }

    #[must_use]
    pub fn rows(&self) -> usize {
        self.prices.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.prices.is_empty() && self.modalities.is_empty() && self.limits.is_empty()
    }

    #[must_use]
    pub fn modality_rows(&self) -> usize {
        self.modalities.len()
    }

    #[must_use]
    pub fn limit_rows(&self) -> usize {
        self.limits.values().map(BTreeMap::len).sum()
    }

    /// Parse a models.dev `api.json` body (Go
    /// `SyncModelCatalog`'s decode + extraction): provider
    /// -> models -> modalities/limit/cost, each aspect
    /// independent (a model with no price still contributes
    /// modalities/limits, as in Go). Prices and modalities
    /// key under every [`catalog_provider_keys`] spelling
    /// (prices also the raw provider id); limits key by the
    /// raw provider id. Whole-body bad JSON (or a non-object
    /// top level) is an error; bad rows/aspects drop and
    /// count.
    pub fn parse_models_dev(body: &[u8], synced_at_ms: i64) -> Result<Self, String> {
        // Borrowed raw slices, no whole-body DOM: peak stays
        // near body + catalog maps instead of ~13x body (see
        // module docs). Only each small aspect object is
        // materialized as a `Value`.
        let providers: RawObject = serde_json::from_slice(body)
            .map_err(|error| format!("decode catalog json: {error}"))?;
        let mut out = Self {
            synced_at_ms: Some(synced_at_ms),
            ..Self::default()
        };
        for (prov_id, prov_data) in &providers.0 {
            if prov_data.get().trim() == "null" {
                continue;
            }
            let Ok(provider) = serde_json::from_str::<RawObject>(prov_data.get()) else {
                out.malformed += 1;
                continue;
            };
            let Some(models_raw) = provider.get("models") else {
                continue;
            };
            if models_raw.get().trim() == "null" {
                continue;
            }
            let Ok(models) = serde_json::from_str::<RawObject>(models_raw.get()) else {
                out.malformed += 1;
                continue;
            };
            // Several upstream ids normalize to the same base
            // and must not stack (Go `seen`): first-seen wins,
            // even when the first carries no price. Document
            // order here; Go map order is nondeterministic.
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for (model_id, model_data) in &models.0 {
                let base = catalog_base_id(model_id);
                if !seen.insert(base.clone()) {
                    continue;
                }
                if model_data.get().trim() == "null" {
                    continue;
                }
                let Ok(model) = serde_json::from_str::<RawObject>(model_data.get()) else {
                    out.malformed += 1;
                    continue;
                };
                // Modalities: declared input flags only, and
                // only a non-empty declaration is stored (Go).
                if let Some(raw) = model.get("modalities")
                    && raw.get().trim() != "null"
                {
                    match serde_json::from_str::<Value>(raw.get())
                        .ok()
                        .and_then(|value| parse_modalities(&value))
                    {
                        Some(declared) if !declared.is_empty() => {
                            for key in catalog_provider_keys(prov_id) {
                                out.modalities.insert(format!("{key}:{base}"), declared);
                            }
                        }
                        Some(_) => {}
                        None => out.malformed += 1,
                    }
                }
                // Limits belong to the gateway: raw provider
                // id -> base, stored when either side is
                // positive (the other side verbatim, Go).
                if let Some(raw) = model.get("limit")
                    && raw.get().trim() != "null"
                {
                    match serde_json::from_str::<Value>(raw.get())
                        .ok()
                        .and_then(|value| parse_limit(&value))
                    {
                        Some(limits) if limits.context_window > 0 || limits.max_output > 0 => {
                            out.limits
                                .entry(prov_id.clone())
                                .or_default()
                                .insert(base.clone(), limits);
                        }
                        Some(_) => {}
                        None => out.malformed += 1,
                    }
                }
                let Some(cost_raw) = model.get("cost") else {
                    continue;
                };
                if cost_raw.get().trim() == "null" {
                    continue;
                }
                let Ok(cost) = serde_json::from_str::<Value>(cost_raw.get()) else {
                    out.malformed += 1;
                    continue;
                };
                let Some(row) = parse_cost_row(&cost) else {
                    out.malformed += 1;
                    continue;
                };
                let mut keys = catalog_provider_keys(prov_id);
                if !keys.iter().any(|key| key == prov_id) {
                    keys.push(prov_id.clone());
                }
                for key in keys {
                    out.prices.insert(format!("{key}:{base}"), row);
                }
            }
        }
        Ok(out)
    }

    /// Go `GetCatalogModalities`: provider-alias keys x the
    /// base id only (no candidate spellings), then the bare
    /// base key a foreign/older writer may have left.
    #[must_use]
    pub fn lookup_modalities(&self, provider: &str, model: &str) -> Option<SyncedModalities> {
        if model.is_empty() || self.modalities.is_empty() {
            return None;
        }
        let base = catalog_base_id(model);
        for key in catalog_provider_keys(&provider.to_lowercase()) {
            if let Some(declared) = self.modalities.get(&format!("{key}:{base}")) {
                return Some(*declared);
            }
        }
        self.modalities.get(&base).copied()
    }

    /// Go `GetCatalogLimits`: provider-alias keys x model
    /// candidates, limits filed under the raw provider id.
    /// `MiniMax` is never lent another gateway's numbers: Go
    /// scopes unregistered `MiniMax` ids to its own map, and
    /// this router has no `MiniMax` registry to prove
    /// registration, so `MiniMax` always reads only its own
    /// map (strongest/no-lending; classified divergence).
    #[must_use]
    pub fn lookup_limits(&self, provider: &str, model: &str) -> Option<SyncedLimits> {
        if model.is_empty() || self.limits.is_empty() {
            return None;
        }
        let candidates = model_candidates(model);
        if provider.eq_ignore_ascii_case("minimax") {
            let by_model = self.limits.get("minimax")?;
            return candidates
                .iter()
                .find_map(|candidate| by_model.get(candidate).copied());
        }
        for key in catalog_provider_keys(provider) {
            if let Some(by_model) = self.limits.get(&key)
                && let Some(limits) = candidates
                    .iter()
                    .find_map(|candidate| by_model.get(candidate).copied())
            {
                return Some(limits);
            }
        }
        None
    }

    /// Go `GetCatalogPricing`: provider-alias keys x model
    /// candidates `[base, full-lower-no-:suffix,
    /// minus-first-segment]`, then the bare candidate keys.
    /// An explicit zero row still prices.
    #[must_use]
    pub fn lookup(&self, provider: &str, model: &str) -> Option<ModelPricing> {
        if model.is_empty() || self.prices.is_empty() {
            return None;
        }
        let candidates = model_candidates(model);
        for key in catalog_provider_keys(provider) {
            for candidate in &candidates {
                if let Some(row) = self.prices.get(&format!("{key}:{candidate}")) {
                    return Some(row.to_model_pricing());
                }
            }
        }
        for candidate in &candidates {
            if let Some(row) = self.prices.get(candidate) {
                return Some(row.to_model_pricing());
            }
        }
        None
    }
}

/// The on-disk cache (`<data_dir>/model-catalog.json`): the
/// synced snapshot plus the persisted `ETag` and last sync
/// error. Go shape `{syncedAt, models, providers, prices}`;
/// `etag` is the JS field, `lastError`/`malformed` are
/// extras foreign loaders ignore, as is `schemaVersion`
/// (see [`CatalogCache::needs_schema_resync`]). The
/// `models`/`providers`
/// sections parse typed into the snapshot; a section whose
/// shape cannot parse typed is still carried as raw JSON
/// and re-emitted verbatim, never clobbered with empty
/// maps. When the snapshot carries typed rows, the typed
/// Go shape is written (unknown foreign keys inside those
/// sections drop, as a Go load+rewrite drops them).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CatalogCache {
    pub synced: SyncedPricing,
    pub etag: Option<String>,
    /// Rust cache schema version (`schemaVersion` extra;
    /// absent in caches written before modalities/limits
    /// landed and in foreign Go/JS caches).
    pub schema_version: Option<u64>,
    pub last_error: String,
    /// Raw JSON of the cache's `models` section, preserved
    /// verbatim when no typed modality rows supersede it;
    /// `None` writes the empty object.
    pub models: Option<Arc<str>>,
    /// Raw JSON of the cache's `providers` section,
    /// preserved verbatim when no typed limit rows
    /// supersede it; `None` writes the empty object.
    pub providers: Option<Arc<str>>,
}

fn section_empty(raw: Option<&str>) -> bool {
    match raw {
        None => true,
        Some(text) => matches!(text.trim(), "" | "{}" | "null"),
    }
}

impl CatalogCache {
    /// Current Rust cache schema: 1 was the pricing-only
    /// cache (implicit, never written); 2 carries typed
    /// modalities/limits. Written on every successful sync
    /// so a healed cache is never re-detected, even if an
    /// upstream body ever carried pricing only.
    pub const CURRENT_SCHEMA_VERSION: u64 = 2;

    /// Pre-schema cache detection: price rows present but
    /// no modality or limit rows and no current schema
    /// stamp — the shape a pricing-only-era cache has.
    /// Such a cache must resync unconditionally: sending
    /// its persisted `ETag` would let a 304 keep
    /// modalities/limits empty forever (JS
    /// `syncModelCatalog` gates `if-none-match` on
    /// `fileVersion === CATALOG_VERSION` for exactly this;
    /// Go never restores the `ETag`, so it cannot hit it).
    /// A foreign cache whose sections are populated —
    /// typed, or raw-preserved in a shape this build does
    /// not parse typed — is current by content and does
    /// not trigger (healing must never clobber foreign
    /// sections); an
    /// empty/absent cache takes the normal first sync.
    #[must_use]
    pub fn needs_schema_resync(&self) -> bool {
        self.schema_version
            .is_none_or(|version| version < Self::CURRENT_SCHEMA_VERSION)
            && self.synced.rows() > 0
            && self.synced.modality_rows() == 0
            && self.synced.limit_rows() == 0
            && section_empty(self.models.as_deref())
            && section_empty(self.providers.as_deref())
    }

    /// Parse a cache file. `syncedAt` accepts an ISO string
    /// (Go writer) or epoch milliseconds (JS writer) or
    /// absence. Bad rows drop and count; a non-object top
    /// level or non-object `prices` is a whole-file error
    /// (the caller falls back to static tables, named).
    /// Borrowed raw slices throughout, so a large foreign
    /// `models`/`providers` section costs its own bytes,
    /// not a DOM expansion.
    pub fn parse_cache(body: &[u8]) -> Result<Self, String> {
        let object: RawObject = serde_json::from_slice(body)
            .map_err(|error| format!("decode catalog cache: {error}"))?;
        let field = |key: &str| -> Option<Value> {
            object
                .get(key)
                .and_then(|raw| serde_json::from_str(raw.get()).ok())
        };
        let mut malformed = field("malformed")
            .as_ref()
            .and_then(Value::as_u64)
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or(0);
        let synced_at_ms = match field("syncedAt") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => {
                if let Some(ms) = parse_rfc3339_ms(&text) {
                    Some(ms)
                } else {
                    malformed += 1;
                    None
                }
            }
            Some(Value::Number(number)) => match number.as_f64() {
                Some(ms) if ms.is_finite() => {
                    #[allow(clippy::cast_possible_truncation)] // Go int64(v)
                    Some(ms as i64)
                }
                _ => {
                    malformed += 1;
                    None
                }
            },
            Some(_) => {
                return Err("decode catalog cache: syncedAt has an unexpected type".to_string());
            }
        };
        let etag = match field("etag") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) if !text.is_empty() => Some(text),
            Some(_) => {
                malformed += 1;
                None
            }
        };
        let schema_version = match field("schemaVersion") {
            None | Some(Value::Null) => None,
            Some(value) => {
                if let Some(version) = value.as_u64() {
                    Some(version)
                } else {
                    malformed += 1;
                    None
                }
            }
        };
        let last_error = field("lastError")
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut prices = BTreeMap::new();
        match object.get("prices") {
            None => {}
            Some(raw) if raw.get().trim() == "null" => {}
            Some(raw) => {
                let Ok(rows) = serde_json::from_str::<RawObject>(raw.get()) else {
                    return Err("decode catalog cache: prices is not an object".to_string());
                };
                for (key, row_raw) in &rows.0 {
                    let parsed = serde_json::from_str::<Value>(row_raw.get())
                        .ok()
                        .and_then(|row| parse_cache_row(&row));
                    match parsed {
                        Some(parsed) => {
                            prices.insert(key.clone(), parsed);
                        }
                        None => malformed += 1,
                    }
                }
            }
        }
        let modalities = parse_cache_models(&object, &mut malformed);
        let limits = parse_cache_providers(&object, &mut malformed);
        // Preserved verbatim, whatever shape a foreign
        // writer left; typed rows supersede on write.
        let preserved = |key: &str| -> Option<Arc<str>> {
            object.get(key).map(|raw| Arc::from(raw.get().trim()))
        };
        Ok(Self {
            synced: SyncedPricing {
                prices,
                modalities,
                limits,
                synced_at_ms,
                malformed,
            },
            etag,
            schema_version,
            last_error,
            models: preserved("models"),
            providers: preserved("providers"),
        })
    }

    /// Serialize in the Go cache shape (2-space indent, as
    /// Go's writer). Typed modality/limit rows write the Go
    /// section shape; with no typed rows, preserved raw
    /// JSON is re-emitted verbatim, and only a cache that
    /// never had the sections writes empty objects. Absent
    /// rates are omitted; an explicit zero rate or limit
    /// side is emitted, as recorded Go output does.
    #[must_use]
    pub fn to_cache_json(&self) -> String {
        fn indent(pretty: &str) -> String {
            pretty.replace('\n', "\n  ")
        }
        let mut parts: Vec<String> = Vec::new();
        if let Some(etag) = &self.etag {
            parts.push(format!(
                "  \"etag\": {}",
                serde_json::to_string(etag).unwrap_or_else(|_| "\"\"".into())
            ));
        }
        if let Some(version) = self.schema_version {
            parts.push(format!("  \"schemaVersion\": {version}"));
        }
        if let Some(ms) = self.synced.synced_at_ms {
            parts.push(format!("  \"syncedAt\": \"{}\"", format_rfc3339_ms(ms)));
        }
        let models_section = if self.synced.modalities.is_empty() {
            self.models.as_deref().unwrap_or("{}").to_string()
        } else {
            let mut models = Map::new();
            for (key, declared) in &self.synced.modalities {
                models.insert(key.clone(), cache_modalities_json(*declared));
            }
            indent(
                &serde_json::to_string_pretty(&Value::Object(models))
                    .unwrap_or_else(|_| "{}".into()),
            )
        };
        parts.push(format!("  \"models\": {models_section}"));
        let providers_section = if self.synced.limits.is_empty() {
            self.providers.as_deref().unwrap_or("{}").to_string()
        } else {
            let mut providers = Map::new();
            for (prov_id, by_model) in &self.synced.limits {
                let mut rows = Map::new();
                for (base, limits) in by_model {
                    rows.insert(base.clone(), cache_limits_json(limits));
                }
                providers.insert(prov_id.clone(), Value::Object(rows));
            }
            indent(
                &serde_json::to_string_pretty(&Value::Object(providers))
                    .unwrap_or_else(|_| "{}".into()),
            )
        };
        parts.push(format!("  \"providers\": {providers_section}"));
        let mut prices = Map::new();
        for (key, row) in &self.synced.prices {
            prices.insert(key.clone(), cache_row_json(row));
        }
        let prices_pretty =
            serde_json::to_string_pretty(&Value::Object(prices)).unwrap_or_else(|_| "{}".into());
        parts.push(format!("  \"prices\": {}", indent(&prices_pretty)));
        if !self.last_error.is_empty() {
            parts.push(format!(
                "  \"lastError\": {}",
                serde_json::to_string(&self.last_error).unwrap_or_else(|_| "\"\"".into())
            ));
        }
        if self.synced.malformed > 0 {
            parts.push(format!("  \"malformed\": {}", self.synced.malformed));
        }
        format!("{{\n{}\n}}\n", parts.join(",\n"))
    }
}

/// Typed `models` cache section (Go shape). A section
/// that is not an object counts once and stays
/// raw-preserved by the caller; bad entries drop and
/// count per entry; any foreign-shaped entry discards
/// the typed section (no-clobber).
fn parse_cache_models(
    object: &RawObject,
    malformed: &mut usize,
) -> BTreeMap<String, SyncedModalities> {
    let mut modalities = BTreeMap::new();
    match object.get("models") {
        None => {}
        Some(raw) if raw.get().trim() == "null" => {}
        Some(raw) => match serde_json::from_str::<RawObject>(raw.get()) {
            Ok(rows) => {
                let mut foreign = false;
                for (key, row_raw) in &rows.0 {
                    let parsed = serde_json::from_str::<Value>(row_raw.get())
                        .map_or(CacheRow::Malformed, |row| parse_cache_modalities(&row));
                    match parsed {
                        CacheRow::Typed(parsed) => {
                            modalities.insert(key.clone(), parsed);
                        }
                        // Foreign shape: the whole section
                        CacheRow::Foreign => foreign = true,
                        CacheRow::Malformed => *malformed += 1,
                    }
                }
                if foreign {
                    modalities.clear();
                }
            }
            Err(_) => *malformed += 1,
        },
    }
    modalities
}

/// Typed `providers` cache section; same rules as
/// [`parse_cache_models`].
fn parse_cache_providers(
    object: &RawObject,
    malformed: &mut usize,
) -> BTreeMap<String, BTreeMap<String, SyncedLimits>> {
    let mut limits: BTreeMap<String, BTreeMap<String, SyncedLimits>> = BTreeMap::new();
    match object.get("providers") {
        None => {}
        Some(raw) if raw.get().trim() == "null" => {}
        Some(raw) => match serde_json::from_str::<RawObject>(raw.get()) {
            Ok(providers) => {
                let mut foreign = false;
                for (prov_id, by_model_raw) in &providers.0 {
                    if by_model_raw.get().trim() == "null" {
                        continue;
                    }
                    let Ok(by_model) = serde_json::from_str::<RawObject>(by_model_raw.get()) else {
                        *malformed += 1;
                        continue;
                    };
                    for (base, row_raw) in &by_model.0 {
                        let parsed = serde_json::from_str::<Value>(row_raw.get())
                            .map_or(CacheRow::Malformed, |row| parse_cache_limits(&row));
                        match parsed {
                            CacheRow::Typed(parsed) => {
                                limits
                                    .entry(prov_id.clone())
                                    .or_default()
                                    .insert(base.clone(), parsed);
                            }
                            CacheRow::Foreign => foreign = true,
                            CacheRow::Malformed => *malformed += 1,
                        }
                    }
                }
                if foreign {
                    limits.clear();
                }
            }
            Err(_) => *malformed += 1,
        },
    }
    limits
}

fn cache_modalities_json(declared: SyncedModalities) -> Value {
    let mut object = Map::new();
    object.insert("vision".to_string(), Value::from(declared.vision));
    object.insert("pdf".to_string(), Value::from(declared.pdf));
    object.insert("audioInput".to_string(), Value::from(declared.audio_input));
    object.insert("videoInput".to_string(), Value::from(declared.video_input));
    Value::Object(object)
}

fn cache_limits_json(limits: &SyncedLimits) -> Value {
    // Both sides always emitted: recorded Go cache output
    // carries an explicit zero side despite the struct's
    // `omitempty` tags (jsontext marshal path).
    let mut object = Map::new();
    object.insert(
        "contextWindow".to_string(),
        Value::from(limits.context_window),
    );
    object.insert("maxOutput".to_string(), Value::from(limits.max_output));
    Value::Object(object)
}

/// One cache-section row: typed Go shape, a foreign shape
/// (the whole section stays raw-preserved, never
/// clobbered), or malformed to drop+count.
enum CacheRow<T> {
    Typed(T),
    Foreign,
    Malformed,
}

/// Cache modality row -> flags. A row with no known flag
/// key is foreign; a present flag that is not a boolean
/// is malformed (Go decode fails the whole load). Missing
/// flags are false; an all-false row is kept, as Go keeps
/// it.
fn parse_cache_modalities(row: &Value) -> CacheRow<SyncedModalities> {
    let Some(row) = row.as_object() else {
        return CacheRow::Foreign;
    };
    if !["vision", "pdf", "audioInput", "videoInput"]
        .iter()
        .any(|key| row.contains_key(*key))
    {
        return CacheRow::Foreign;
    }
    let flag = |key: &str| -> Option<bool> {
        match row.get(key) {
            None | Some(Value::Null) => Some(false),
            Some(value) => value.as_bool(),
        }
    };
    match (|| {
        Some(SyncedModalities {
            vision: flag("vision")?,
            pdf: flag("pdf")?,
            audio_input: flag("audioInput")?,
            video_input: flag("videoInput")?,
        })
    })() {
        Some(typed) => CacheRow::Typed(typed),
        None => CacheRow::Malformed,
    }
}

/// Cache limit row -> limits: neither known side key is
/// foreign; a present side that is not an integer is
/// malformed. Values are kept verbatim (Go load keeps
/// zero/negative; only positive sides fill a gap).
fn parse_cache_limits(row: &Value) -> CacheRow<SyncedLimits> {
    let Some(row) = row.as_object() else {
        return CacheRow::Foreign;
    };
    if !row.contains_key("contextWindow") && !row.contains_key("maxOutput") {
        return CacheRow::Foreign;
    }
    let side = |key: &str| -> Option<i64> {
        match row.get(key) {
            None | Some(Value::Null) => Some(0),
            Some(value) => value.as_i64(),
        }
    };
    match (|| {
        Some(SyncedLimits {
            context_window: side("contextWindow")?,
            max_output: side("maxOutput")?,
        })
    })() {
        Some(typed) => CacheRow::Typed(typed),
        None => CacheRow::Malformed,
    }
}

fn cache_row_json(row: &SyncedPrice) -> Value {
    let mut object = Map::new();
    for (key, rate) in [
        ("input", row.input),
        ("output", row.output),
        ("cached", row.cached),
        ("reasoning", row.reasoning),
        ("cache_creation", row.cache_creation),
    ] {
        if let Some(rate) = rate {
            object.insert(key.to_string(), json_number(rate));
        }
    }
    if let Some(tier) = row.long_context {
        let mut tier_object = Map::new();
        tier_object.insert("threshold".to_string(), Value::from(tier.threshold));
        for (key, rate) in [
            ("input", tier.input),
            ("output", tier.output),
            ("cached", tier.cached),
            ("reasoning", tier.reasoning),
            ("cache_creation", tier.cache_creation),
        ] {
            if let Some(rate) = rate {
                tier_object.insert(key.to_string(), json_number(rate));
            }
        }
        object.insert("long_context".to_string(), Value::Object(tier_object));
    }
    Value::Object(object)
}

fn json_number(rate: f64) -> Value {
    serde_json::Number::from_f64(rate).map_or(Value::Null, Value::Number)
}

/// A present rate: `Ok(Some)` usable, `Ok(None)` absent or
/// null (Go `*float64` nil), `Err` malformed/negative/
/// non-finite (the row drops; Go passes negatives through).
fn rate_of(object: &Map<String, Value>, key: &str) -> Result<Option<f64>, ()> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_f64() {
            Some(rate) if rate.is_finite() && rate >= 0.0 => Ok(Some(rate)),
            _ => Err(()),
        },
    }
}

/// models.dev `modalities` object -> declared flags, or
/// `None` to drop+count that aspect: non-object, `input`
/// present but not an array, or a non-string entry (Go
/// fails the whole sync on the type error). Unknown input
/// names are ignored exactly as Go/JS ignore them; output
/// modalities are not read (Go/JS sync reads input only).
fn parse_modalities(value: &Value) -> Option<SyncedModalities> {
    let object = value.as_object()?;
    let mut declared = SyncedModalities::default();
    match object.get("input") {
        None | Some(Value::Null) => {}
        Some(Value::Array(inputs)) => {
            for input in inputs {
                match input.as_str()? {
                    "image" => declared.vision = true,
                    "pdf" => declared.pdf = true,
                    "audio" => declared.audio_input = true,
                    "video" => declared.video_input = true,
                    _ => {}
                }
            }
        }
        Some(_) => return None,
    }
    Some(declared)
}

/// models.dev `limit` object -> limits, or `None` to
/// drop+count that aspect: non-object, or a present
/// context/output that is not an integer (Go `int` decode
/// fails the whole sync). Absent/null sides are zero.
fn parse_limit(value: &Value) -> Option<SyncedLimits> {
    let object = value.as_object()?;
    let side = |key: &str| -> Option<i64> {
        match object.get(key) {
            None | Some(Value::Null) => Some(0),
            Some(value) => value.as_i64(),
        }
    };
    Some(SyncedLimits {
        context_window: side("context")?,
        max_output: side("output")?,
    })
}

/// models.dev cost object -> row, or `None` to drop+count:
/// non-object cost, missing/invalid input or output, any
/// invalid present rate, or a malformed `tiers` shape. The
/// tier is Go's first `type=context`, size>0, both-rates
/// entry; other tiers are ignored exactly as Go ignores
/// them.
fn parse_cost_row(cost: &Value) -> Option<SyncedPrice> {
    let cost = cost.as_object()?;
    let input = rate_of(cost, "input").ok()?;
    let output = rate_of(cost, "output").ok()?;
    if input.is_none() || output.is_none() {
        return None;
    }
    let cached = rate_of(cost, "cache_read").ok()?;
    let reasoning = rate_of(cost, "reasoning").ok()?;
    let cache_creation = rate_of(cost, "cache_write").ok()?;
    let mut long_context = None;
    match cost.get("tiers") {
        None | Some(Value::Null) => {}
        Some(Value::Array(tiers)) => {
            for tier in tiers {
                let Some(tier) = tier.as_object() else {
                    continue;
                };
                let Some(meta) = tier.get("tier").and_then(Value::as_object) else {
                    continue;
                };
                if meta.get("type").and_then(Value::as_str) != Some("context") {
                    continue;
                }
                let Some(size) = meta.get("size").and_then(Value::as_i64) else {
                    continue;
                };
                if size <= 0 {
                    continue;
                }
                let tier_input = rate_of(tier, "input").ok()?;
                let tier_output = rate_of(tier, "output").ok()?;
                if tier_input.is_none() || tier_output.is_none() {
                    continue;
                }
                long_context = Some(SyncedLongContext {
                    threshold: size,
                    input: tier_input,
                    output: tier_output,
                    cached: rate_of(tier, "cache_read").ok()?,
                    reasoning: rate_of(tier, "reasoning").ok()?,
                    cache_creation: rate_of(tier, "cache_write").ok()?,
                });
                break;
            }
        }
        Some(_) => return None,
    }
    Some(SyncedPrice {
        input,
        output,
        cached,
        reasoning,
        cache_creation,
        long_context,
    })
}

/// Cache price row -> row, or `None` to drop+count. A tier
/// without threshold/input/output is dropped alone (Go's
/// lookup ignores it); negative rates drop the row.
fn parse_cache_row(row: &Value) -> Option<SyncedPrice> {
    let row = row.as_object()?;
    let input = rate_of(row, "input").ok()?;
    let output = rate_of(row, "output").ok()?;
    if input.is_none() || output.is_none() {
        return None;
    }
    let mut long_context = None;
    if let Some(tier) = row.get("long_context")
        && !tier.is_null()
    {
        let tier = tier.as_object()?;
        let threshold = tier.get("threshold").and_then(Value::as_i64).unwrap_or(0);
        let tier_input = rate_of(tier, "input").ok()?;
        let tier_output = rate_of(tier, "output").ok()?;
        if threshold > 0 && tier_input.is_some() && tier_output.is_some() {
            long_context = Some(SyncedLongContext {
                threshold,
                input: tier_input,
                output: tier_output,
                cached: rate_of(tier, "cached").ok()?,
                reasoning: rate_of(tier, "reasoning").ok()?,
                cache_creation: rate_of(tier, "cache_creation").ok()?,
            });
        } else {
            // Still validate present optional rates so a
            // negative tier rate drops the row, not just the
            // tier.
            rate_of(tier, "cached").ok()?;
            rate_of(tier, "reasoning").ok()?;
            rate_of(tier, "cache_creation").ok()?;
        }
    }
    Some(SyncedPrice {
        input,
        output,
        cached: rate_of(row, "cached").ok()?,
        reasoning: rate_of(row, "reasoning").ok()?,
        cache_creation: rate_of(row, "cache_creation").ok()?,
        long_context,
    })
}

/// Go `catalogBaseID`: lowercase, strip everything through
/// the FIRST `/`, then cut at the first `:`. (The Go comment
/// says last `/`; the code strips the first segment, and
/// the code is what was recorded. JS strips the last
/// segment — a stated divergence.)
#[must_use]
pub fn catalog_base_id(model_id: &str) -> String {
    let lower = model_id.to_lowercase();
    let after_slash = match lower.find('/') {
        Some(idx) => &lower[idx + 1..],
        None => &lower,
    };
    match after_slash.find(':') {
        Some(idx) => after_slash[..idx].to_string(),
        None => after_slash.to_string(),
    }
}

/// Go `GetCatalogPricing` candidate spellings, in order.
fn model_candidates(model: &str) -> Vec<String> {
    let base = catalog_base_id(model);
    let lower = model.to_lowercase();
    let full = match lower.find(':') {
        Some(idx) => &lower[..idx],
        None => &lower,
    };
    let mut candidates = vec![base.clone()];
    if full != base {
        candidates.push(full.to_string());
    }
    if let Some(idx) = full.find('/')
        && full[idx + 1..] != base
    {
        candidates.push(full[idx + 1..].to_string());
    }
    candidates
}

fn alias_lookup(table: &'static [(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    table
        .binary_search_by(|(alias, _)| (*alias).cmp(key))
        .ok()
        .map(|index| table[index].1)
}

/// Go `ResolveAlias`: canonical id for a short alias, else
/// the input unchanged.
#[must_use]
pub fn resolve_alias(alias: &str) -> &str {
    alias_lookup(PROVIDER_ALIAS_MAP, alias).unwrap_or(alias)
}

/// Go `catalogProviderKeys`: the id, its canonical id, the
/// models.dev id either maps to, and every local spelling
/// that maps back to either. Reverse expansion follows the
/// sorted tables (Go map order is nondeterministic).
#[must_use]
pub fn catalog_provider_keys(provider_id: &str) -> Vec<String> {
    let mut keys: Vec<String> = Vec::with_capacity(4);
    let mut add = |id: &str| {
        if !id.is_empty() && !keys.iter().any(|key| key == id) {
            keys.push(id.to_string());
        }
    };
    let id = provider_id.to_lowercase();
    add(&id);
    let canonical = resolve_alias(&id).to_string();
    add(&canonical);
    if let Some(mapped) = alias_lookup(PROVIDER_ALIASES, &id) {
        add(mapped);
    }
    if let Some(mapped) = alias_lookup(PROVIDER_ALIASES, &canonical) {
        add(mapped);
    }
    for (local, upstream) in PROVIDER_ALIASES {
        if *upstream == id || *upstream == canonical {
            add(local);
        }
    }
    for (alias, target) in PROVIDER_ALIAS_MAP {
        if *target == id || *target == canonical {
            add(alias);
        }
    }
    keys
}

// ---------- RFC3339 (Go time.RFC3339 on UTC) ----------

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// UTC RFC3339 for an epoch-ms instant.
#[must_use]
pub fn format_rfc3339_ms(now_ms: i64) -> String {
    let days = now_ms.div_euclid(86_400_000);
    let day_ms = now_ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let (hour, minute, second) = (
        day_ms / 3_600_000,
        day_ms % 3_600_000 / 60_000,
        day_ms % 60_000 / 1000,
    );
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Parse an RFC3339 timestamp to epoch ms (`T` separator,
/// optional fractional seconds, `Z` or `±HH:MM` offset).
#[must_use]
pub fn parse_rfc3339_ms(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<i64> { text.get(range)?.parse().ok() };
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = &text[19..];
    let mut frac_ms = 0_i64;
    if let Some(stripped) = rest.strip_prefix('.') {
        let digits: String = stripped.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return None;
        }
        let mut padded = digits.clone();
        while padded.len() < 3 {
            padded.push('0');
        }
        frac_ms = padded[..3].parse().ok()?;
        rest = &stripped[digits.len()..];
    }
    let offset_ms = if rest == "Z" {
        0
    } else {
        let sign = match rest.as_bytes().first() {
            Some(b'+') => 1_i64,
            Some(b'-') => -1,
            _ => return None,
        };
        if rest.len() != 6 || rest.as_bytes()[3] != b':' {
            return None;
        }
        let hours: i64 = rest[1..3].parse().ok()?;
        let minutes: i64 = rest[4..6].parse().ok()?;
        if hours > 23 || minutes > 59 {
            return None;
        }
        sign * (hours * 60 + minutes) * 60_000
    };
    let month_u = u32::try_from(month).ok()?;
    let day_u = u32::try_from(day).ok()?;
    if civil_from_days(days_from_civil(year, month_u, day_u)) != (year, month_u, day_u) {
        return None;
    }
    Some(
        days_from_civil(year, month_u, day_u) * 86_400_000
            + (hour * 3600 + minute * 60 + second) * 1000
            + frac_ms
            - offset_ms,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synced(body: &str) -> SyncedPricing {
        SyncedPricing::parse_models_dev(body.as_bytes(), 1_767_225_600_000).expect("parse")
    }

    #[test]
    fn parse_keys_aliases_and_zero() {
        let parsed = synced(
            r#"{
              "anthropic": {"models": {
                "claude-x": {"cost": {"input": 3, "output": 15, "cache_read": 0.3, "cache_write": 3.75}},
                "free-x": {"cost": {"input": 0, "output": 0}}
              }},
              "opencode": {"models": {
                "vendor/paid-x:free": {"cost": {"input": 1, "output": 2}}
              }}
            }"#,
        );
        // anthropic expands to claude/cc/ant spellings;
        // opencode to oc + the bridge/acp locals.
        for provider in ["anthropic", "claude", "cc", "ant"] {
            let p = parsed.lookup(provider, "claude-x").expect(provider);
            assert_eq!(p.input_per_1m, 3.0);
            assert_eq!(p.cached_per_1m, 0.3);
            assert_eq!(p.cache_creation_per_1m, 3.75);
        }
        assert!(
            parsed
                .lookup("anthropic", "free-x")
                .expect("zero")
                .is_zero()
        );
        // Base strips first segment + :suffix at write time.
        for provider in ["opencode", "oc", "opencode-acp"] {
            assert_eq!(
                parsed
                    .lookup(provider, "paid-x")
                    .expect(provider)
                    .input_per_1m,
                1.0
            );
        }
        assert_eq!(parsed.malformed, 0);
    }

    #[test]
    fn parse_drops_and_counts_bad_rows() {
        let parsed = synced(
            r#"{"p": {"models": {
              "ok": {"cost": {"input": 1, "output": 2}},
              "no-output": {"cost": {"input": 1}},
              "negative": {"cost": {"input": -1, "output": 2}},
              "text": {"cost": {"input": "1", "output": 2}},
              "no-cost": {},
              "null-cost": {"cost": null},
              "bad-tier-rate": {"cost": {"input": 1, "output": 2,
                "tiers": [{"input": -5, "output": 9, "tier": {"type": "context", "size": 100}}]}}
            }},
            "broken": 42}"#,
        );
        assert!(parsed.lookup("p", "ok").is_some());
        for model in ["no-output", "negative", "text", "no-cost", "bad-tier-rate"] {
            assert!(parsed.lookup("p", model).is_none(), "{model}");
        }
        // no-output + negative + text + bad-tier + broken
        // provider; no-cost/null-cost are not malformed.
        assert_eq!(parsed.malformed, 5);
        assert!(SyncedPricing::parse_models_dev(b"{nope", 0).is_err());
        assert!(SyncedPricing::parse_models_dev(b"[1]", 0).is_err());
    }

    #[test]
    fn parse_tier_first_context_and_dedupe() {
        let parsed = synced(
            r#"{"p": {"models": {
              "a/m": {"cost": {"input": 1, "output": 2, "tiers": [
                {"input": 9, "output": 9, "tier": {"type": "other", "size": 10}},
                {"input": 8, "output": 8, "tier": {"type": "context", "size": 0}},
                {"input": 4, "output": 5, "cache_read": 0.4, "tier": {"type": "context", "size": 272000}},
                {"input": 6, "output": 7, "tier": {"type": "context", "size": 500000}}
              ]}},
              "b/m": {"cost": {"input": 99, "output": 99}}
            }}}"#,
        );
        let p = parsed.lookup("p", "m").expect("tiered");
        assert_eq!(p.input_per_1m, 1.0, "first-seen dedupe wins");
        let tier = p.long_context.expect("tier");
        assert_eq!(tier.threshold, 272_000);
        assert_eq!(tier.input_per_1m, 4.0);
        assert_eq!(tier.cached_per_1m, 0.4);
    }

    #[test]
    fn lookup_candidates_and_bare_key() {
        let mut parsed = SyncedPricing::empty();
        let row = SyncedPrice {
            input: Some(7.0),
            output: Some(8.0),
            ..SyncedPrice::default()
        };
        parsed.prices.insert("p:b/c".to_string(), row);
        parsed.prices.insert("bare-x".to_string(), row);
        // base of a/b/c is b/c (first segment stripped).
        assert!(parsed.lookup("p", "a/b/c").is_some());
        assert!(parsed.lookup("p", "a/b/c:free").is_some());
        assert!(parsed.lookup("other", "bare-x").is_some());
        assert!(parsed.lookup("p", "").is_none());
        assert_eq!(catalog_base_id("Vendor/Model:X"), "model");
        assert_eq!(catalog_base_id("a/b/c"), "b/c");
    }

    #[test]
    fn cache_round_trip_and_epoch_ms() {
        let cache = CatalogCache {
            synced: synced(
                r#"{"anthropic": {"models": {"claude-x": {"cost": {"input": 0, "output": 2}}}}}"#,
            ),
            etag: Some("\"abc\"".to_string()),
            last_error: String::new(),
            ..CatalogCache::default()
        };
        let text = cache.to_cache_json();
        assert!(text.contains("\"models\": {}"), "{text}");
        assert!(
            text.contains("\"input\": 0"),
            "explicit zero emitted: {text}"
        );
        let back = CatalogCache::parse_cache(text.as_bytes()).expect("round trip");
        assert_eq!(back.etag.as_deref(), Some("\"abc\""));
        assert_eq!(back.synced.synced_at_ms, Some(1_767_225_600_000));
        assert_eq!(
            back.synced
                .lookup("claude", "claude-x")
                .expect("row")
                .output_per_1m,
            2.0
        );
        // JS epoch-ms syncedAt + bare key + bad row counted.
        let js = CatalogCache::parse_cache(
            br#"{"v":1,"etag":"e","syncedAt":1767225600000,"models":{},"providers":{},
                 "prices":{"bare-x":{"input":1,"output":2},"p:neg":{"input":-1,"output":2},
                           "p:half":{"input":1}}}"#,
        )
        .expect("js cache");
        assert_eq!(js.synced.synced_at_ms, Some(1_767_225_600_000));
        assert_eq!(js.synced.malformed, 2);
        assert!(js.synced.lookup("any", "bare-x").is_some());
        assert!(CatalogCache::parse_cache(b"garbage").is_err());
        assert!(CatalogCache::parse_cache(br#"{"prices":42}"#).is_err());
    }

    #[test]
    fn foreign_sections_preserved_verbatim() {
        // A Go/JS-written cache carries modalities/limits in
        // models/providers; a pricing-only rewrite must not
        // clobber them with empty maps.
        let foreign = br#"{"syncedAt":"2026-01-01T00:00:00Z",
          "models":{"claude-x":{"modalities":{"input":["text","image"]},"limit":{"context":200000}}},
          "providers":{"anthropic":{"name":"Anthropic","api":"https://api.anthropic.com"}},
          "prices":{"anthropic:claude-x":{"input":3,"output":15}}}"#;
        let cache = CatalogCache::parse_cache(foreign).expect("foreign cache");
        let text = cache.to_cache_json();
        assert!(
            text.contains(r#""models": {"claude-x":{"modalities":{"input":["text","image"]},"limit":{"context":200000}}}"#),
            "{text}"
        );
        assert!(
            text.contains(r#""providers": {"anthropic":{"name":"Anthropic","api":"https://api.anthropic.com"}}"#),
            "{text}"
        );
        let back = CatalogCache::parse_cache(text.as_bytes()).expect("round trip");
        assert_eq!(back.models, cache.models);
        assert_eq!(back.providers, cache.providers);
        assert_eq!(
            back.synced
                .lookup("anthropic", "claude-x")
                .expect("row")
                .input_per_1m,
            3.0
        );
    }

    #[test]
    fn lane_keying_gap_is_exact() {
        // Consequence stated in doctor/docs: Zen lane prices
        // via opencode canonicalization; Kilo lane
        // (kc/kilocode) never reaches models.dev kilo rows.
        let parsed = synced(
            r#"{"opencode":{"models":{"zen-x":{"cost":{"input":1,"output":2}}}},
                "kilo":{"models":{"kilo-x":{"cost":{"input":3,"output":4}}}}}"#,
        );
        for provider in ["opencode", "oc", "opencode-acp"] {
            assert!(parsed.lookup(provider, "zen-x").is_some(), "{provider}");
        }
        assert!(parsed.lookup("zen", "zen-x").is_none(), "direct zen misses");
        for provider in ["kilocode", "kc"] {
            assert!(parsed.lookup(provider, "kilo-x").is_none(), "{provider}");
        }
        for provider in ["kilo", "kilo-gateway", "kgw"] {
            assert!(parsed.lookup(provider, "kilo-x").is_some(), "{provider}");
        }
    }

    #[test]
    fn modalities_limits_parse_and_lookup() {
        let parsed = synced(
            r#"{
              "anthropic": {"models": {
                "claude-x": {"modalities": {"input": ["text", "image", "pdf"]},
                             "limit": {"context": 200000, "output": 8192},
                             "cost": {"input": 3, "output": 15}},
                "text-x": {"modalities": {"input": ["text"]},
                           "limit": {"context": 0, "output": 0}}
              }},
              "kilo": {"models": {
                "kilo-x": {"modalities": {"input": ["audio", "video"]},
                           "limit": {"context": 262144, "output": 32768}}
              }},
              "opencode": {"models": {
                "vendor/zen-x:free": {"modalities": {"input": ["image"]},
                                      "limit": {"context": 128000}}
              }}
            }"#,
        );
        assert_eq!(parsed.malformed, 0);
        for provider in ["anthropic", "claude", "cc", "ant"] {
            let m = parsed
                .lookup_modalities(provider, "claude-x")
                .expect(provider);
            assert!(m.vision && m.pdf && !m.audio_input && !m.video_input);
            let l = parsed
                .lookup_limits(provider, "vendor/claude-x:free")
                .expect(provider);
            assert_eq!((l.context_window, l.max_output), (200_000, 8_192));
        }
        // Text-only declaration stores nothing (Go).
        assert!(parsed.lookup_modalities("anthropic", "text-x").is_none());
        assert!(parsed.lookup_limits("anthropic", "text-x").is_none());
        // Kilo keying gap is exact for modalities/limits too:
        // kc/kilocode never reach models.dev kilo rows.
        for provider in ["kilocode", "kc"] {
            assert!(
                parsed.lookup_modalities(provider, "kilo-x").is_none(),
                "{provider}"
            );
            assert!(
                parsed.lookup_limits(provider, "kilo-x").is_none(),
                "{provider}"
            );
        }
        for provider in ["kilo", "kilo-gateway", "kgw"] {
            let m = parsed
                .lookup_modalities(provider, "kilo-x")
                .expect(provider);
            assert!(m.audio_input && m.video_input);
            assert_eq!(
                parsed
                    .lookup_limits(provider, "kilo-x")
                    .expect(provider)
                    .context_window,
                262_144
            );
        }
        // Zen lane via opencode canonicalization; direct zen misses.
        assert!(parsed.lookup_modalities("oc", "zen-x").expect("oc").vision);
        assert_eq!(
            parsed
                .lookup_limits("opencode", "zen-x")
                .expect("oc")
                .max_output,
            0
        );
        assert!(parsed.lookup_modalities("zen", "zen-x").is_none());
        assert!(parsed.lookup_limits("zen", "zen-x").is_none());
    }

    #[test]
    fn modalities_limits_malformed_aspects_drop_and_count() {
        let parsed = synced(
            r#"{"p": {"models": {
              "bad-mod": {"modalities": {"input": "image"},
                          "limit": {"context": 1000, "output": 10},
                          "cost": {"input": 1, "output": 2}},
              "bad-limit": {"modalities": {"input": ["image"]},
                            "limit": {"context": 1.5, "output": 10}},
              "neg-ctx": {"limit": {"context": -5, "output": 1024}}
            }}}"#,
        );
        // Each bad aspect drops alone; the rest still lands.
        assert!(parsed.lookup_modalities("p", "bad-mod").is_none());
        assert_eq!(
            parsed
                .lookup_limits("p", "bad-mod")
                .expect("limit")
                .context_window,
            1000
        );
        assert!(parsed.lookup("p", "bad-mod").is_some());
        assert!(
            parsed
                .lookup_modalities("p", "bad-limit")
                .expect("mod")
                .vision
        );
        assert!(parsed.lookup_limits("p", "bad-limit").is_none());
        // Go stores a negative side verbatim when the other
        // side is positive; only positive sides fill gaps.
        let neg = parsed.lookup_limits("p", "neg-ctx").expect("neg");
        assert_eq!((neg.context_window, neg.max_output), (-5, 1024));
        assert_eq!(parsed.malformed, 2);
    }

    #[test]
    fn minimax_limits_never_lent() {
        let parsed = synced(
            r#"{"zai": {"models": {"glm-5": {"limit": {"context": 9999, "output": 999}}}},
                "minimax": {"models": {"own-x": {"limit": {"context": 1000, "output": 100}}}}}"#,
        );
        assert!(parsed.lookup_limits("minimax", "glm-5").is_none());
        assert_eq!(
            parsed
                .lookup_limits("minimax", "own-x")
                .expect("own")
                .context_window,
            1000
        );
        assert_eq!(
            parsed
                .lookup_limits("glm", "glm-5")
                .expect("glm")
                .context_window,
            9999
        );
    }

    #[test]
    fn cache_typed_sections_round_trip() {
        let cache = CatalogCache {
            synced: synced(
                r#"{"anthropic": {"models": {"claude-x": {
                    "modalities": {"input": ["image"]},
                    "limit": {"context": 200000, "output": 8192},
                    "cost": {"input": 3, "output": 15}}}}}"#,
            ),
            ..CatalogCache::default()
        };
        let text = cache.to_cache_json();
        assert!(text.contains("\"vision\": true"), "{text}");
        assert!(text.contains("\"contextWindow\": 200000"), "{text}");
        let back = CatalogCache::parse_cache(text.as_bytes()).expect("round trip");
        assert_eq!(back.synced.modalities, cache.synced.modalities);
        assert_eq!(back.synced.limits, cache.synced.limits);
        assert_eq!(back.synced.malformed, 0);
        // Bare modality key + all-false row from a foreign
        // writer still resolve (Go load keeps both).
        let foreign = CatalogCache::parse_cache(
            br#"{"models":{"bare-x":{"vision":false,"pdf":false,"audioInput":true,"videoInput":false}},
                 "providers":{"kilo":{"kilo-x":{"contextWindow":262144}}},"prices":{}}"#,
        )
        .expect("foreign typed");
        assert!(
            foreign
                .synced
                .lookup_modalities("any", "bare-x")
                .expect("bare")
                .audio_input
        );
        assert_eq!(
            foreign
                .synced
                .lookup_limits("kilo", "kilo-x")
                .expect("kilo")
                .max_output,
            0
        );
    }

    #[test]
    fn schema_resync_detection_matrix() {
        // Pre-schema pricing-only cache: prices, empty
        // sections, persisted ETag, no stamp.
        let pre = CatalogCache::parse_cache(
            br#"{"etag":"\"v1\"","syncedAt":"2026-01-01T00:00:00Z","models":{},"providers":{},
                 "prices":{"opencode:x":{"input":1,"output":2}}}"#,
        )
        .expect("pre-schema");
        assert!(pre.needs_schema_resync());
        assert_eq!(pre.schema_version, None);
        // Healed stamp round-trips and clears detection
        // even with pricing-only content.
        let healed = CatalogCache {
            schema_version: Some(CatalogCache::CURRENT_SCHEMA_VERSION),
            ..pre.clone()
        };
        let back = CatalogCache::parse_cache(healed.to_cache_json().as_bytes()).expect("healed");
        assert_eq!(
            back.schema_version,
            Some(CatalogCache::CURRENT_SCHEMA_VERSION)
        );
        assert!(!back.needs_schema_resync());
        // Populated foreign sections are current by content.
        let foreign = CatalogCache::parse_cache(
            br#"{"models":{"bare-x":{"vision":true}},"providers":{},
                 "prices":{"opencode:x":{"input":1,"output":2}}}"#,
        )
        .expect("foreign");
        assert!(!foreign.needs_schema_resync());
        // Raw-preserved foreign sections exempt too.
        let raw_foreign = CatalogCache::parse_cache(
            br#"{"models":{"x":{"limit":{"context":128000}}},"providers":{"p":{"name":"P"}},
                 "prices":{"opencode:x":{"input":1,"output":2}}}"#,
        )
        .expect("raw foreign");
        assert!(!raw_foreign.needs_schema_resync());
        // Empty cache takes the normal first sync.
        assert!(!CatalogCache::default().needs_schema_resync());
        // Bad stamp counts malformed and still detects.
        let bad = CatalogCache::parse_cache(
            br#"{"schemaVersion":"two","models":{},"providers":{},
                 "prices":{"opencode:x":{"input":1,"output":2}}}"#,
        )
        .expect("bad stamp");
        assert_eq!(bad.schema_version, None);
        assert_eq!(bad.synced.malformed, 1);
        assert!(bad.needs_schema_resync());
    }

    #[test]
    fn rfc3339_round_trip() {
        assert_eq!(format_rfc3339_ms(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            parse_rfc3339_ms("2026-01-01T00:00:00Z"),
            Some(1_767_225_600_000)
        );
        assert_eq!(
            parse_rfc3339_ms("2026-01-01T07:00:00.500+07:00"),
            Some(1_767_225_600_500)
        );
        assert_eq!(parse_rfc3339_ms("2026-02-31T00:00:00Z"), None);
    }
}
