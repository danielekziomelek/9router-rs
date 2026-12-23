//! Paid-model pricing: rate tables, resolution, user overlay,
//! cost calculation, and OpenRouter-shaped model pricing.
//!
//! Ported from 9router-go `internal/pricing` at pin `82f140b`
//! (`cost.go`, `user_pricing.go`, `format.go`, `tables.go`),
//! three-way checked against decolua/9router
//! `open-sse/providers/pricing.js` at pin `44e0aa4`.
//!
//! Deliberate divergences, recorded in `docs/PORTING.md`:
//!
//! - The models.dev synced-catalog layer (see
//!   `pricing_synced`) resolves after the free check, not
//!   before it as in Go: free wins over synced for
//!   `big-pickle`-class ids, JS-aligned for `cline-free/`
//!   (JS checks synced only when not free, cline-free only).
//!   Overlay and the provider table still beat synced, as in
//!   both. No rate is invented: a synced miss falls through
//!   to the static tables exactly as before.
//! - The user overlay is passed explicitly instead of Go's
//!   process-global map, and lane spellings (`zen`/`oc`,
//!   `kilo`/`kc`) canonicalize to `opencode`/`kilocode` so one
//!   operator row prices the wire stamp, activity, and models
//!   list alike (this router publishes bare ids, not Go's
//!   prefixed ones).
//! - Overlay rows with a negative or non-finite rate are dropped
//!   (Go accepts them); a price is not a credit.
//!
//! Go wins over JS where they differ: the 1-hour cache-write
//! term is `cache_creation_rate * 8 / 5` (JS prices it from an
//! explicit `cache_creation_1h` rate or `input * 2`), and the
//! long-context partial merge keeps a standard optional rate
//! only when it is positive (JS object spread would keep a
//! negative standard rate).

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Serialize;

#[path = "pricing_synced.rs"]
mod synced;
#[path = "pricing_tables.rs"]
mod tables;

pub use synced::{
    CatalogCache, SyncedLimits, SyncedLongContext, SyncedModalities, SyncedPrice, SyncedPricing,
    catalog_base_id, catalog_provider_keys, format_rfc3339_ms, parse_rfc3339_ms, resolve_alias,
};

use tables::{MODEL_PRICING, PATTERN_PRICING, PROVIDER_PRICING};

/// Long-context tier: rates for a prompt longer than
/// `threshold` tokens. All rates are USD per 1M tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LongContextPricing {
    pub threshold: i64,
    pub input_per_1m: f64,
    pub output_per_1m: f64,
    pub cached_per_1m: f64,
    pub reasoning_per_1m: f64,
    pub cache_creation_per_1m: f64,
}

impl LongContextPricing {
    #[must_use]
    pub const fn new(
        threshold: i64,
        input_per_1m: f64,
        output_per_1m: f64,
        cached_per_1m: f64,
        reasoning_per_1m: f64,
        cache_creation_per_1m: f64,
    ) -> Self {
        Self {
            threshold,
            input_per_1m,
            output_per_1m,
            cached_per_1m,
            reasoning_per_1m,
            cache_creation_per_1m,
        }
    }
}

/// Per-million-token rates for one model, USD per 1M tokens.
/// A zero optional rate means "fall back" (cached and
/// cache-creation to input, reasoning to output), as in Go.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ModelPricing {
    pub input_per_1m: f64,
    pub output_per_1m: f64,
    pub cached_per_1m: f64,
    pub reasoning_per_1m: f64,
    pub cache_creation_per_1m: f64,
    pub long_context: Option<LongContextPricing>,
}

impl ModelPricing {
    #[must_use]
    pub const fn new(
        input_per_1m: f64,
        output_per_1m: f64,
        cached_per_1m: f64,
        reasoning_per_1m: f64,
        cache_creation_per_1m: f64,
    ) -> Self {
        Self {
            input_per_1m,
            output_per_1m,
            cached_per_1m,
            reasoning_per_1m,
            cache_creation_per_1m,
            long_context: None,
        }
    }

    #[must_use]
    pub const fn with_long_context(mut self, long_context: LongContextPricing) -> Self {
        self.long_context = Some(long_context);
        self
    }

    /// Every rate is zero (Go's `rates == (ModelPricing{})`
    /// overlay drop; a long-context tier alone is not a price
    /// the overlay can carry, and table rows never look like
    /// this).
    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.input_per_1m == 0.0
            && self.output_per_1m == 0.0
            && self.cached_per_1m == 0.0
            && self.reasoning_per_1m == 0.0
            && self.cache_creation_per_1m == 0.0
            && self.long_context.is_none()
    }

    /// All rates finite and non-negative.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        [
            self.input_per_1m,
            self.output_per_1m,
            self.cached_per_1m,
            self.reasoning_per_1m,
            self.cache_creation_per_1m,
        ]
        .iter()
        .all(|rate| rate.is_finite() && *rate >= 0.0)
    }
}

/// Token counts the cost formula reads. `prompt_tokens` is
/// cache-inclusive: cached and cache-creation tokens are
/// subsets of it. `cache_creation_1h_tokens` is the 1-hour-TTL
/// share of `cache_creation_tokens`, never an addition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TokenCounts {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cache_creation_tokens: i64,
    pub cache_creation_1h_tokens: i64,
    pub reasoning_tokens: i64,
}

/// The input/output split behind a total cost (the wire's
/// `cost_details` sides).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CostBreakdown {
    pub prompt_cost: f64,
    pub completion_cost: f64,
}

/// Operator price overlay (`userModelPricing` settings):
/// provider -> model -> rates. Keys are normalized on
/// construction (trimmed, lowercased, lane spellings
/// canonicalized); empty keys, all-zero rows, and rows with a
/// negative or non-finite rate are dropped.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UserPricing {
    rows: BTreeMap<String, BTreeMap<String, ModelPricing>>,
}

/// Canonical provider spelling for overlay keys and pricing
/// seeds: this router's two lanes answer to several names
/// (`zen`/`oc`/`opencode`, `kilo`/`kc`/`kilocode`) and one
/// operator row must price every surface. Other providers pass
/// through trimmed and lowercased.
#[must_use]
pub fn canonical_provider(provider: &str) -> String {
    match provider.trim().to_ascii_lowercase().as_str() {
        "zen" | "oc" | "opencode" => "opencode".to_string(),
        "kilo" | "kc" | "kilocode" => "kilocode".to_string(),
        other => other.to_string(),
    }
}

impl UserPricing {
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Build from raw provider/model rows, normalizing keys
    /// and dropping unusable rows. Later rows win a normalized
    /// key collision, deterministically.
    #[must_use]
    pub fn from_rows(
        rows: impl IntoIterator<Item = (String, Vec<(String, ModelPricing)>)>,
    ) -> Self {
        let mut normalized: BTreeMap<String, BTreeMap<String, ModelPricing>> = BTreeMap::new();
        for (provider, models) in rows {
            let provider = canonical_provider(&provider);
            if provider.is_empty() {
                continue;
            }
            for (model, rates) in models {
                let model = model.trim().to_lowercase();
                if model.is_empty() || rates.is_zero() || !rates.is_valid() {
                    continue;
                }
                normalized
                    .entry(provider.clone())
                    .or_default()
                    .insert(model, rates);
            }
        }
        normalized.retain(|_, models| !models.is_empty());
        Self { rows: normalized }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Go `LookupUserPricing`: provider (canonicalized here,
    /// lowercased in Go) with a `-cn` suffix fallback, then
    /// model candidates full / dots-to-hyphens / path tail.
    #[must_use]
    pub fn lookup(&self, provider: &str, model: &str) -> Option<ModelPricing> {
        if self.rows.is_empty() || provider.is_empty() || model.is_empty() {
            return None;
        }
        let provider = canonical_provider(provider);
        let row = self.rows.get(&provider).or_else(|| {
            provider
                .strip_suffix("-cn")
                .and_then(|base| self.rows.get(base))
        })?;
        let lower = model.to_lowercase();
        let dotted = lower.replace('.', "-");
        let tail = lower.rsplit('/').next().unwrap_or(&lower);
        for key in [lower.as_str(), dotted.as_str(), tail] {
            if key.is_empty() {
                continue;
            }
            if let Some(rates) = row.get(key) {
                return Some(*rates);
            }
        }
        None
    }
}

/// The pair a turn is priced with: serving provider, wire
/// model, and the overlay snapshot taken when the turn was
/// forwarded. One calculation feeds the Anthropic wire stamp
/// and the activity ledger.
#[derive(Debug, Clone, PartialEq)]
pub struct PricingSeed {
    pub provider: String,
    pub model: String,
    pub user: UserPricing,
    /// Synced-catalog snapshot taken with the overlay; shared
    /// (`Arc`) so seeding a turn never clones the price map.
    pub synced: Arc<SyncedPricing>,
}

impl Default for PricingSeed {
    fn default() -> Self {
        Self {
            provider: String::new(),
            model: String::new(),
            user: UserPricing::empty(),
            synced: SyncedPricing::empty_arc(),
        }
    }
}

impl PricingSeed {
    #[must_use]
    pub fn new(provider: &str, model: &str, user: UserPricing, synced: Arc<SyncedPricing>) -> Self {
        Self {
            provider: canonical_provider(provider),
            model: model.to_string(),
            user,
            synced,
        }
    }

    /// Price one turn: `None` when nothing prices the model
    /// (the caller omits cost fields rather than inventing a
    /// rate). A priced zero total still returns `Some`; the
    /// stamp layer decides omission, as Go's `StampCost` does.
    #[must_use]
    pub fn estimate(&self, tokens: TokenCounts) -> Option<(CostBreakdown, f64)> {
        if self.provider.is_empty() || self.model.is_empty() {
            return None;
        }
        estimate_cost_breakdown(
            &self.provider,
            &self.model,
            tokens,
            &self.user,
            &self.synced,
        )
    }
}

/// Go `IsFreeModel`: the `cline-free/` namespace and the known
/// free id `big-pickle`, case-insensitive. A `-free`/`:free`
/// suffix alone is not free here (the models-list format
/// checks that separately, as Go does).
#[must_use]
pub fn is_free_model(model: &str) -> bool {
    let lower = model.to_lowercase();
    lower.starts_with("cline-free/") || lower == "big-pickle"
}

/// Go `GetPricingForModel` with the free check moved ahead
/// of the synced layer (see the module divergences): user
/// overlay, provider table, free namespace, synced catalog,
/// canonical table (tail, then full id), ordered patterns;
/// on a miss, one retry with the pricing suffix stripped
/// (`[1m]`, codex `-review`), rerunning the whole chain.
#[must_use]
pub fn get_pricing(
    provider: &str,
    model: &str,
    user: &UserPricing,
    synced: &SyncedPricing,
) -> Option<ModelPricing> {
    if model.is_empty() {
        return None;
    }
    if let Some(pricing) = resolve_exact(provider, model, user, synced) {
        return Some(pricing);
    }
    let stripped = strip_pricing_suffix(provider, model);
    if stripped != model && !stripped.is_empty() {
        return resolve_exact(provider, &stripped, user, synced);
    }
    None
}

fn resolve_exact(
    provider: &str,
    model: &str,
    user: &UserPricing,
    synced: &SyncedPricing,
) -> Option<ModelPricing> {
    if let Some(pricing) = user.lookup(provider, model) {
        return Some(pricing);
    }
    let provider_lower = provider.to_lowercase();
    if let Ok(index) = PROVIDER_PRICING
        .binary_search_by(|(p, m, _)| (*p, *m).cmp(&(provider_lower.as_str(), model)))
    {
        return Some(PROVIDER_PRICING[index].2);
    }
    if is_free_model(model) {
        return Some(ModelPricing::default());
    }
    if let Some(pricing) = synced.lookup(provider, model) {
        return Some(pricing);
    }
    let base = model.rsplit('/').next().unwrap_or(model);
    for key in [base, model] {
        if let Ok(index) = MODEL_PRICING.binary_search_by(|(id, _)| (*id).cmp(key)) {
            return Some(MODEL_PRICING[index].1);
        }
    }
    for (pattern, pricing) in PATTERN_PRICING {
        if match_pattern(pattern, base) || match_pattern(pattern, model) {
            return Some(*pricing);
        }
    }
    None
}

/// Go `stripPricingSuffix`: trailing `[1m]` always (trimmed,
/// case-insensitive); on codex/cx a trailing `-review` too,
/// except ids containing `/` or exactly `codex-auto-review`.
/// `-free`/`:free`/`cline-free/` are never stripped.
fn strip_pricing_suffix(provider: &str, model: &str) -> String {
    fn strip_ext(id: &str) -> &str {
        let bytes = id.as_bytes();
        if bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b"[1m]") {
            id[..id.len() - 4].trim()
        } else {
            id
        }
    }
    let base = strip_ext(model.trim());
    if !provider.eq_ignore_ascii_case("codex") && !provider.eq_ignore_ascii_case("cx") {
        return base.to_string();
    }
    if base.contains('/') || base == "codex-auto-review" {
        return base.to_string();
    }
    let base = base.strip_suffix("-review").unwrap_or(base);
    strip_ext(base).to_string()
}

/// Go `matchPricingPattern`: `*` matches any run including
/// `/`, the whole string must match, case-insensitive.
fn match_pattern(pattern: &str, model: &str) -> bool {
    if !pattern.is_ascii() || !model.is_ascii() {
        // Table patterns are ASCII; a non-ASCII model id can
        // still match a `*` run. Lowercase both and retry on
        // bytes (the folded forms are what Go's EqualFold
        // compares for the scripts model ids use).
        return match_pattern_ascii(
            &pattern.to_lowercase().into_bytes(),
            &model.to_lowercase().into_bytes(),
        );
    }
    match_pattern_ascii(pattern.as_bytes(), model.as_bytes())
}

fn match_pattern_ascii(pattern: &[u8], model: &[u8]) -> bool {
    let Some(star) = pattern.iter().position(|byte| *byte == b'*') else {
        return pattern.eq_ignore_ascii_case(model);
    };
    let mut model = model;
    if star > 0 {
        if model.len() < star || !model[..star].eq_ignore_ascii_case(&pattern[..star]) {
            return false;
        }
        model = &model[star..];
    }
    let mut seg = &pattern[star..];
    while let Some(next) = seg[1..].iter().position(|byte| *byte == b'*') {
        let frag = &seg[1..=next];
        if !frag.is_empty() {
            let Some(idx) = index_fold(model, frag) else {
                return false;
            };
            model = &model[idx + frag.len()..];
        }
        seg = &seg[next + 1..];
    }
    let last = &seg[1..];
    model.len() >= last.len() && model[model.len() - last.len()..].eq_ignore_ascii_case(last)
}

fn index_fold(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .find(|start| haystack[*start..*start + needle.len()].eq_ignore_ascii_case(needle))
}

/// Go `longContextPricing`: the tier applies only when the
/// prompt strictly exceeds the threshold; input/output are
/// overwritten outright, optional rates take the tier value
/// when nonzero, else the standard value when positive.
fn long_context_pricing(tokens: TokenCounts, pricing: ModelPricing) -> ModelPricing {
    let Some(tier) = pricing.long_context else {
        return pricing;
    };
    if tier.threshold <= 0 || tokens.prompt_tokens <= tier.threshold {
        return pricing;
    }
    let mut merged = pricing;
    merged.input_per_1m = tier.input_per_1m;
    merged.output_per_1m = tier.output_per_1m;
    if tier.cached_per_1m != 0.0 {
        merged.cached_per_1m = tier.cached_per_1m;
    } else if pricing.cached_per_1m <= 0.0 {
        merged.cached_per_1m = pricing.cached_per_1m;
    }
    if tier.reasoning_per_1m != 0.0 {
        merged.reasoning_per_1m = tier.reasoning_per_1m;
    } else if pricing.reasoning_per_1m <= 0.0 {
        merged.reasoning_per_1m = pricing.reasoning_per_1m;
    }
    if tier.cache_creation_per_1m != 0.0 {
        merged.cache_creation_per_1m = tier.cache_creation_per_1m;
    } else if pricing.cache_creation_per_1m <= 0.0 {
        merged.cache_creation_per_1m = pricing.cache_creation_per_1m;
    }
    merged.long_context = None;
    merged
}

/// Go `CalculateCostBreakdown`, term order preserved so the
/// total is bit-identical: input, cached, output, reasoning,
/// 1-hour write, remaining write.
#[must_use]
#[allow(clippy::cast_precision_loss)] // token counts, as Go float64(int)
pub fn calculate_cost_breakdown(
    tokens: TokenCounts,
    pricing: ModelPricing,
) -> (CostBreakdown, f64) {
    let pricing = long_context_pricing(tokens, pricing);
    let non_cached_input =
        (tokens.prompt_tokens - tokens.cached_tokens - tokens.cache_creation_tokens).max(0);
    let input_term = non_cached_input as f64 / 1_000_000.0 * pricing.input_per_1m;
    let cached_term = if tokens.cached_tokens > 0 {
        let rate = if pricing.cached_per_1m == 0.0 {
            pricing.input_per_1m
        } else {
            pricing.cached_per_1m
        };
        tokens.cached_tokens as f64 / 1_000_000.0 * rate
    } else {
        0.0
    };
    let output_term = tokens.completion_tokens as f64 / 1_000_000.0 * pricing.output_per_1m;
    let reasoning_term = if tokens.reasoning_tokens > 0 {
        let rate = if pricing.reasoning_per_1m == 0.0 {
            pricing.output_per_1m
        } else {
            pricing.reasoning_per_1m
        };
        tokens.reasoning_tokens as f64 / 1_000_000.0 * rate
    } else {
        0.0
    };
    let (mut write_1h_term, mut write_rest_term) = (0.0, 0.0);
    if tokens.cache_creation_tokens > 0 {
        let rate = if pricing.cache_creation_per_1m == 0.0 {
            pricing.input_per_1m
        } else {
            pricing.cache_creation_per_1m
        };
        let hourly = tokens
            .cache_creation_1h_tokens
            .min(tokens.cache_creation_tokens);
        if hourly > 0 {
            // 2x input over 1.25x input is exactly 1.6x the
            // 5-minute rate (Go; JS diverges, Go wins).
            write_1h_term = hourly as f64 / 1_000_000.0 * rate * 8.0 / 5.0;
        }
        write_rest_term = (tokens.cache_creation_tokens - hourly) as f64 / 1_000_000.0 * rate;
    }
    let mut total = input_term;
    total += cached_term;
    total += output_term;
    total += reasoning_term;
    total += write_1h_term;
    total += write_rest_term;
    (
        CostBreakdown {
            prompt_cost: input_term + cached_term + write_1h_term + write_rest_term,
            completion_cost: output_term + reasoning_term,
        },
        total,
    )
}

/// Go `EstimateCostBreakdown`: `None` when nothing prices the
/// model.
#[must_use]
pub fn estimate_cost_breakdown(
    provider: &str,
    model: &str,
    tokens: TokenCounts,
    user: &UserPricing,
    synced: &SyncedPricing,
) -> Option<(CostBreakdown, f64)> {
    let pricing = get_pricing(provider, model, user, synced)?;
    Some(calculate_cost_breakdown(tokens, pricing))
}

/// OpenRouter-shaped pricing for the models list (Go
/// `OpenRouterPricing`): per-token strings plus per-1M
/// numbers, optional rates only when positive.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenRouterPricing {
    pub prompt: String,
    pub completion: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_cache_read: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_cache_write: Option<String>,
    pub input: f64,
    pub output: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<f64>,
}

/// Go `FormatPerTokenPrice`: fixed 12 decimals, trailing
/// zeros/dot trimmed, zero is `"0"`.
#[must_use]
pub fn format_per_token_price(rate_per_1m: f64) -> String {
    if rate_per_1m == 0.0 {
        return "0".to_string();
    }
    let text = format!("{:.12}", rate_per_1m / 1_000_000.0);
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text.is_empty() {
        "0".to_string()
    } else {
        text.to_string()
    }
}

/// Go `BuildOpenRouterPricing`: free models (namespace,
/// known-free, `-free`/`:free` suffix) publish zero pricing
/// before the overlay is consulted — preserved exactly, so an
/// overlay row pricing a free-suffixed id stamps cost on the
/// wire but still lists as zero here. `None` when unpriced.
#[must_use]
pub fn build_openrouter_pricing(
    provider: &str,
    model: &str,
    user: &UserPricing,
    synced: &SyncedPricing,
) -> Option<OpenRouterPricing> {
    let lower = model.to_lowercase();
    if is_free_model(model) || lower.ends_with("-free") || lower.ends_with(":free") {
        return Some(OpenRouterPricing {
            prompt: "0".to_string(),
            completion: "0".to_string(),
            input_cache_read: None,
            input_cache_write: None,
            input: 0.0,
            output: 0.0,
            cached: None,
            cache_creation: None,
            reasoning: None,
        });
    }
    let pricing = get_pricing(provider, model, user, synced)?;
    Some(OpenRouterPricing {
        prompt: format_per_token_price(pricing.input_per_1m),
        completion: format_per_token_price(pricing.output_per_1m),
        input_cache_read: (pricing.cached_per_1m > 0.0)
            .then(|| format_per_token_price(pricing.cached_per_1m)),
        input_cache_write: (pricing.cache_creation_per_1m > 0.0)
            .then(|| format_per_token_price(pricing.cache_creation_per_1m)),
        input: pricing.input_per_1m,
        output: pricing.output_per_1m,
        cached: (pricing.cached_per_1m > 0.0).then_some(pricing.cached_per_1m),
        cache_creation: (pricing.cache_creation_per_1m > 0.0)
            .then_some(pricing.cache_creation_per_1m),
        reasoning: (pricing.reasoning_per_1m > 0.0).then_some(pricing.reasoning_per_1m),
    })
}

/// Table sizes, for the ledger/report and generator checks:
/// (canonical, provider, pattern) row counts.
#[must_use]
pub fn table_counts() -> (usize, usize, usize) {
    (
        MODEL_PRICING.len(),
        PROVIDER_PRICING.len(),
        PATTERN_PRICING.len(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlay(provider: &str, model: &str, rates: ModelPricing) -> UserPricing {
        UserPricing::from_rows([(provider.to_string(), vec![(model.to_string(), rates)])])
    }

    #[test]
    fn tables_are_complete_and_sorted() {
        assert_eq!(table_counts(), (162, 239, 54));
        assert!(MODEL_PRICING.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(
            PROVIDER_PRICING
                .windows(2)
                .all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1))
        );
    }

    #[test]
    fn resolution_order_and_free() {
        let empty = UserPricing::empty();
        // Canonical exact.
        let p = get_pricing(
            "opencode",
            "claude-sonnet-4.5",
            &empty,
            &SyncedPricing::empty(),
        )
        .expect("canonical");
        assert_eq!(p.input_per_1m, 3.0);
        // Tail after vendor prefix.
        let p = get_pricing(
            "kilocode",
            "anthropic/claude-sonnet-4.5",
            &empty,
            &SyncedPricing::empty(),
        )
        .expect("tail");
        assert_eq!(p.input_per_1m, 3.0);
        // Provider table beats canonical.
        let p =
            get_pricing("gh", "gpt-5.3-codex", &empty, &SyncedPricing::empty()).expect("provider");
        assert_eq!(p.cache_creation_per_1m, 1.75);
        // Free namespace and known-free price at zero, priced.
        assert!(
            get_pricing("opencode", "big-pickle", &empty, &SyncedPricing::empty())
                .expect("big-pickle")
                .is_zero()
        );
        assert!(
            get_pricing(
                "opencode",
                "cline-free/claude-sonnet-4.5",
                &empty,
                &SyncedPricing::empty()
            )
            .expect("cline-free")
            .is_zero()
        );
        // Unpriced stays unpriced.
        assert!(
            get_pricing(
                "opencode",
                "no-such-model-xyz",
                &empty,
                &SyncedPricing::empty()
            )
            .is_none()
        );
        assert!(get_pricing("opencode", "", &empty, &SyncedPricing::empty()).is_none());
    }

    #[test]
    fn pattern_order_case_and_shadowing() {
        let empty = UserPricing::empty();
        // Earlier pattern wins: *-codex-high before codex-*.
        let p = get_pricing(
            "opencode",
            "GPT-5-CODEX-HIGH",
            &empty,
            &SyncedPricing::empty(),
        )
        .expect("pattern");
        assert_eq!(p.input_per_1m, 8.0);
        // * crosses slashes.
        let p = get_pricing(
            "opencode",
            "vendor/claude-opus-9",
            &empty,
            &SyncedPricing::empty(),
        )
        .expect("slash");
        assert_eq!(p.input_per_1m, 5.0);
    }

    #[test]
    fn suffix_stripping() {
        let empty = UserPricing::empty();
        assert!(
            get_pricing(
                "opencode",
                "claude-sonnet-4.5[1m]",
                &empty,
                &SyncedPricing::empty()
            )
            .is_some()
        );
        assert!(
            get_pricing(
                "opencode",
                " claude-sonnet-4.5 [1M] ",
                &empty,
                &SyncedPricing::empty()
            )
            .is_some()
        );
        assert!(
            get_pricing(
                "cx",
                "gpt-5.3-codex-review",
                &empty,
                &SyncedPricing::empty()
            )
            .is_some()
        );
        assert!(
            get_pricing(
                "codex",
                "gpt-5.3-codex[1m]-review",
                &empty,
                &SyncedPricing::empty()
            )
            .is_some()
        );
        // The slash / codex-auto-review exceptions only stop
        // the suffix retry; patterns may still price those ids
        // on their own (codex-* here), exactly as in Go.
        assert!(get_pricing("cx", "codex-auto-review", &empty, &SyncedPricing::empty()).is_some());
        // -free is never stripped to a paid rate via suffix,
        // though a pattern may still price the id itself.
        let p = get_pricing(
            "opencode",
            "claude-sonnet-4.5-free",
            &empty,
            &SyncedPricing::empty(),
        );
        assert!(p.is_none() || (p.expect("pattern").input_per_1m - 3.0).abs() < 1e-12);
    }

    #[test]
    fn overlay_wins_and_normalizes() {
        let user = overlay(
            " Zen ",
            "Paid-Model",
            ModelPricing::new(2.0, 4.0, 0.0, 0.0, 0.0),
        );
        // Lane spellings all hit the same row.
        for provider in ["zen", "oc", "opencode", "OPENCODE"] {
            let p = get_pricing(provider, "paid-model", &user, &SyncedPricing::empty())
                .expect(provider);
            assert_eq!(p.input_per_1m, 2.0);
        }
        // Overlay beats the free check and canonical table.
        let user = overlay(
            "opencode",
            "big-pickle",
            ModelPricing::new(1.0, 1.0, 0.0, 0.0, 0.0),
        );
        assert_eq!(
            get_pricing("opencode", "big-pickle", &user, &SyncedPricing::empty())
                .expect("overlay free")
                .input_per_1m,
            1.0
        );
        // -cn fallback, dot/hyphen, tail.
        let user = overlay(
            "minimax",
            "MiniMax-M4",
            ModelPricing::new(9.0, 9.0, 0.0, 0.0, 0.0),
        );
        assert_eq!(
            get_pricing(
                "minimax-cn",
                "vendor/minimax-m4",
                &user,
                &SyncedPricing::empty()
            )
            .expect("cn tail")
            .input_per_1m,
            9.0
        );
        // Zero and invalid rows drop.
        assert!(overlay("opencode", "m", ModelPricing::default()).is_empty());
        assert!(overlay("opencode", "m", ModelPricing::new(-1.0, 1.0, 0.0, 0.0, 0.0)).is_empty());
        assert!(
            overlay(
                "opencode",
                "m",
                ModelPricing::new(f64::INFINITY, 1.0, 0.0, 0.0, 0.0)
            )
            .is_empty()
        );
    }

    #[test]
    fn cost_formula_terms_and_fallbacks() {
        let pricing = ModelPricing::new(3.0, 15.0, 0.3, 0.0, 3.75);
        let tokens = TokenCounts {
            prompt_tokens: 1_000_000,
            completion_tokens: 100_000,
            cached_tokens: 400_000,
            cache_creation_tokens: 100_000,
            cache_creation_1h_tokens: 25_000,
            reasoning_tokens: 10_000,
        };
        let (breakdown, total) = calculate_cost_breakdown(tokens, pricing);
        // input 500k*3 + cached 400k*0.3 + write1h 25k*3.75*1.6
        // + writeRest 75k*3.75, all /1M.
        let prompt = 1.5 + 0.12 + 0.15 + 0.28125;
        // output 100k*15 + reasoning 10k*15 (fallback) /1M.
        let completion = 1.5 + 0.15;
        assert!((breakdown.prompt_cost - prompt).abs() < 1e-12);
        assert!((breakdown.completion_cost - completion).abs() < 1e-12);
        assert!((total - (prompt + completion)).abs() < 1e-12);
        // Cached+creation beyond prompt clamps non-cached to 0;
        // 1h subset clamps to total creation.
        let tokens = TokenCounts {
            prompt_tokens: 100,
            completion_tokens: 0,
            cached_tokens: 90,
            cache_creation_tokens: 50,
            cache_creation_1h_tokens: 500,
            reasoning_tokens: 0,
        };
        let (_, total) = calculate_cost_breakdown(tokens, pricing);
        let expected = 90.0 / 1e6 * 0.3 + 50.0 / 1e6 * 3.75 * 8.0 / 5.0;
        assert!((total - expected).abs() < 1e-15);
    }

    #[test]
    fn long_context_threshold_boundary() {
        let empty = UserPricing::empty();
        let pricing =
            get_pricing("opencode", "gpt-6-sol", &empty, &SyncedPricing::empty()).expect("tiered");
        let at = TokenCounts {
            prompt_tokens: 272_000,
            ..TokenCounts::default()
        };
        let over = TokenCounts {
            prompt_tokens: 272_001,
            ..TokenCounts::default()
        };
        let (_, total_at) = calculate_cost_breakdown(at, pricing);
        let (_, total_over) = calculate_cost_breakdown(over, pricing);
        assert!((total_at - 272_000.0 / 1e6 * 2.0).abs() < 1e-12);
        assert!((total_over - 272_001.0 / 1e6 * 4.0).abs() < 1e-12);
    }

    #[test]
    fn openrouter_format_and_free_zero() {
        let empty = UserPricing::empty();
        let p = build_openrouter_pricing(
            "anthropic",
            "claude-sonnet-4.5",
            &empty,
            &SyncedPricing::empty(),
        )
        .expect("priced");
        assert_eq!(p.prompt, "0.000003");
        assert_eq!(p.completion, "0.000015");
        assert_eq!(p.input_cache_read.as_deref(), Some("0.0000003"));
        assert_eq!(p.input, 3.0);
        assert_eq!(p.cached, Some(0.3));
        let free =
            build_openrouter_pricing("opencode", "iceman-free", &empty, &SyncedPricing::empty())
                .expect("free");
        assert_eq!(free.prompt, "0");
        assert_eq!(free.input, 0.0);
        assert!(
            build_openrouter_pricing(
                "opencode",
                "no-such-model-xyz",
                &empty,
                &SyncedPricing::empty()
            )
            .is_none()
        );
        assert_eq!(format_per_token_price(0.0), "0");
        assert_eq!(format_per_token_price(1.25), "0.00000125");
        assert_eq!(format_per_token_price(0.0028), "0.0000000028");
    }

    #[test]
    fn synced_resolution_order() {
        // Synced rows for: a canonical model, a provider-table
        // model, both free ids, and a pattern-only model.
        let synced = SyncedPricing::parse_models_dev(
            br#"{
              "opencode": {"models": {
                "claude-sonnet-4.5": {"cost": {"input": 99, "output": 99}},
                "big-pickle": {"cost": {"input": 5, "output": 5}},
                "cline-free/claude-sonnet-4.5": {"cost": {"input": 6, "output": 6}},
                "gpt-5-codex-high": {"cost": {"input": 7, "output": 7}},
                "synced-only-x": {"cost": {"input": 1.5, "output": 2.5}}
              }},
              "gh": {"models": {
                "gpt-5.3-codex": {"cost": {"input": 88, "output": 88}}
              }}
            }"#,
            0,
        )
        .expect("synced parse");
        let empty = UserPricing::empty();
        // Synced beats canonical (99, not the table's 3) and
        // patterns (7, not *-codex-high's 8).
        assert_eq!(
            get_pricing("opencode", "claude-sonnet-4.5", &empty, &synced)
                .expect("synced canonical")
                .input_per_1m,
            99.0
        );
        assert_eq!(
            get_pricing("opencode", "gpt-5-codex-high", &empty, &synced)
                .expect("synced pattern")
                .input_per_1m,
            7.0
        );
        // Provider table beats synced (gh row, not 88).
        assert_eq!(
            get_pricing("gh", "gpt-5.3-codex", &empty, &synced)
                .expect("provider beats synced")
                .cache_creation_per_1m,
            1.75
        );
        // Free beats synced: the deliberate Go divergence.
        // big-pickle and cline-free/<paid> stay zero even
        // with a paid synced row under the same base.
        assert!(
            get_pricing("opencode", "big-pickle", &empty, &synced)
                .expect("big-pickle free")
                .is_zero()
        );
        assert!(
            get_pricing("opencode", "cline-free/claude-sonnet-4.5", &empty, &synced)
                .expect("cline-free free")
                .is_zero()
        );
        // Overlay beats synced.
        let user = overlay(
            "opencode",
            "synced-only-x",
            ModelPricing::new(3.0, 4.0, 0.0, 0.0, 0.0),
        );
        assert_eq!(
            get_pricing("opencode", "synced-only-x", &user, &synced)
                .expect("overlay beats synced")
                .input_per_1m,
            3.0
        );
        // Synced-only model prices; suffix retry reruns the
        // chain into the synced layer; miss falls through.
        assert_eq!(
            get_pricing("oc", "synced-only-x", &empty, &synced)
                .expect("synced only")
                .input_per_1m,
            1.5
        );
        assert_eq!(
            get_pricing("opencode", "synced-only-x[1m]", &empty, &synced)
                .expect("suffix retry synced")
                .input_per_1m,
            1.5
        );
        assert!(get_pricing("opencode", "no-such-model-xyz", &empty, &synced).is_none());
        // Seed carries the snapshot into the estimate.
        let seed = PricingSeed::new(
            "zen",
            "synced-only-x",
            UserPricing::empty(),
            std::sync::Arc::new(synced),
        );
        let (_, total) = seed
            .estimate(TokenCounts {
                prompt_tokens: 1_000_000,
                completion_tokens: 1_000_000,
                ..TokenCounts::default()
            })
            .expect("seed estimate");
        assert!((total - 4.0).abs() < 1e-12);
    }
}
