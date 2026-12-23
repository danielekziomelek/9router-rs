//! Generated pricing tables.
//!
//! Source: 9router-go `internal/pricing/tables.go` at pin
//! `82f140b`, itself generated from decolua/9router
//! `open-sse/providers/pricing.js` upstream v0.5.91 plus
//! provider-specific additions in the Go tree. Rates are
//! USD per 1M tokens and are a static snapshot, not live
//! prices; the models.dev synced-catalog layer is a named
//! remainder in `docs/PORTING.md`. Both source projects are
//! MIT-licensed; see the repository license and ledger.
//! Regenerate by parsing the pinned Go `tables.go` maps
//! (canonical/provider sorted, patterns in source order)
//! and re-running the pricing recording; never hand-edit a
//! rate.

#![allow(clippy::unreadable_literal)] // generated rate literals, verbatim

use super::{LongContextPricing, ModelPricing};

/// Canonical model rows (162), sorted for binary search.
pub(super) static MODEL_PRICING: &[(&str, ModelPricing)] = &[
    ("MiniMax-M2.1", ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5)),
    ("MiniMax-M2.5", ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5)),
    ("MiniMax-M2.7", ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5)),
    ("MiniMax-M3", ModelPricing::new(0.3, 1.2, 0.06, 1.8, 0.3)),
    (
        "agnes-3.0-pro",
        ModelPricing::new(0.45, 0.9, 0.045, 0.0, 0.0),
    ),
    ("auto", ModelPricing::new(2.0, 8.0, 1.0, 12.0, 2.0)),
    (
        "claude-3-5-sonnet-20241022",
        ModelPricing::new(3.0, 15.0, 1.5, 15.0, 3.0),
    ),
    (
        "claude-fable-5",
        ModelPricing::new(10.0, 50.0, 1.0, 50.0, 12.5),
    ),
    (
        "claude-fable-5-1",
        ModelPricing::new(10.0, 50.0, 0.25, 50.0, 12.5),
    ),
    (
        "claude-fable-5-2",
        ModelPricing::new(8.0, 40.0, 0.2, 40.0, 10.0),
    ),
    (
        "claude-haiku-4-5-20251001",
        ModelPricing::new(1.0, 5.0, 0.1, 5.0, 1.25),
    ),
    (
        "claude-haiku-4.5",
        ModelPricing::new(0.5, 2.5, 0.05, 3.75, 0.5),
    ),
    (
        "claude-haiku-5-5",
        ModelPricing::new(0.1, 0.5, 0.01, 0.5, 0.125)
            .with_long_context(LongContextPricing::new(100000, 0.5, 2.5, 0.05, 2.5, 0.625)),
    ),
    (
        "claude-mythos-5",
        ModelPricing::new(10.0, 50.0, 1.0, 50.0, 12.5),
    ),
    (
        "claude-mythos-5-1",
        ModelPricing::new(10.0, 50.0, 0.25, 50.0, 12.5),
    ),
    (
        "claude-mythos-5-2",
        ModelPricing::new(8.0, 40.0, 0.2, 40.0, 10.0),
    ),
    (
        "claude-opus-4-20250514",
        ModelPricing::new(15.0, 25.0, 7.5, 112.5, 15.0),
    ),
    (
        "claude-opus-4-5-20251101",
        ModelPricing::new(5.0, 25.0, 0.5, 25.0, 6.25),
    ),
    (
        "claude-opus-4-5-thinking",
        ModelPricing::new(5.0, 25.0, 0.5, 37.5, 5.0),
    ),
    (
        "claude-opus-4-6",
        ModelPricing::new(5.0, 25.0, 0.5, 25.0, 6.25),
    ),
    (
        "claude-opus-4-6-thinking",
        ModelPricing::new(5.0, 25.0, 0.5, 37.5, 5.0),
    ),
    (
        "claude-opus-4.1",
        ModelPricing::new(5.0, 25.0, 0.5, 37.5, 5.0),
    ),
    (
        "claude-opus-4.5",
        ModelPricing::new(5.0, 25.0, 0.5, 37.5, 5.0),
    ),
    (
        "claude-opus-4.6",
        ModelPricing::new(5.0, 25.0, 0.5, 37.5, 5.0),
    ),
    (
        "claude-opus-5-5",
        ModelPricing::new(4.0, 20.0, 0.2, 20.0, 5.0),
    ),
    (
        "claude-opus-5-5-high",
        ModelPricing::new(4.0, 20.0, 0.2, 20.0, 5.0),
    ),
    (
        "claude-opus-5-5-low",
        ModelPricing::new(4.0, 20.0, 0.2, 20.0, 5.0),
    ),
    (
        "claude-opus-5-5-max",
        ModelPricing::new(4.0, 20.0, 0.2, 20.0, 5.0),
    ),
    (
        "claude-opus-5-5-medium",
        ModelPricing::new(4.0, 20.0, 0.2, 20.0, 5.0),
    ),
    (
        "claude-opus-5-5-thinking",
        ModelPricing::new(4.0, 20.0, 0.2, 20.0, 5.0),
    ),
    (
        "claude-sonnet-4",
        ModelPricing::new(3.0, 15.0, 0.3, 22.5, 3.0),
    ),
    (
        "claude-sonnet-4-20250514",
        ModelPricing::new(3.0, 15.0, 1.5, 15.0, 3.0),
    ),
    (
        "claude-sonnet-4-5-20250929",
        ModelPricing::new(3.0, 15.0, 0.3, 15.0, 3.75),
    ),
    (
        "claude-sonnet-4-6",
        ModelPricing::new(3.0, 15.0, 0.3, 15.0, 3.75),
    ),
    (
        "claude-sonnet-4.5",
        ModelPricing::new(3.0, 15.0, 0.3, 22.5, 3.0),
    ),
    (
        "claude-sonnet-4.6",
        ModelPricing::new(3.0, 15.0, 0.3, 22.5, 3.0),
    ),
    (
        "claude-sonnet-5",
        ModelPricing::new(2.0, 10.0, 0.2, 10.0, 2.5),
    ),
    (
        "claude-sonnet-5-5",
        ModelPricing::new(2.0, 10.0, 0.1, 10.0, 2.5),
    ),
    (
        "claude-sonnet-5-5-high",
        ModelPricing::new(2.0, 10.0, 0.1, 10.0, 2.5),
    ),
    (
        "claude-sonnet-5-5-low",
        ModelPricing::new(2.0, 10.0, 0.1, 10.0, 2.5),
    ),
    (
        "claude-sonnet-5-5-max",
        ModelPricing::new(2.0, 10.0, 0.1, 10.0, 2.5),
    ),
    (
        "claude-sonnet-5-5-medium",
        ModelPricing::new(2.0, 10.0, 0.1, 10.0, 2.5),
    ),
    (
        "claude-sonnet-5-5-thinking",
        ModelPricing::new(2.0, 10.0, 0.1, 10.0, 2.5),
    ),
    ("coder-model", ModelPricing::new(1.5, 6.0, 0.75, 9.0, 1.5)),
    (
        "codestral-latest",
        ModelPricing::new(0.3, 0.9, 0.0, 0.0, 0.0),
    ),
    (
        "codestral-mamba-latest",
        ModelPricing::new(0.15, 0.15, 0.0, 0.0, 0.0),
    ),
    (
        "deepseek-chat",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.14),
    ),
    (
        "deepseek-flash",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.14),
    ),
    (
        "deepseek-r1",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.14),
    ),
    (
        "deepseek-reasoner",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.14),
    ),
    (
        "deepseek-v3.2-chat",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.14),
    ),
    (
        "deepseek-v3.2-reasoner",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.14),
    ),
    (
        "deepseek-v4-flash",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.14),
    ),
    (
        "deepseek-v4-pro",
        ModelPricing::new(0.435, 0.87, 0.003625, 0.87, 0.435),
    ),
    (
        "deepseek-v4.1-flash",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.14),
    ),
    (
        "gemini-2.5-flash",
        ModelPricing::new(0.3, 2.5, 0.03, 3.75, 0.3),
    ),
    (
        "gemini-2.5-flash-lite",
        ModelPricing::new(0.15, 1.25, 0.015, 1.875, 0.15),
    ),
    (
        "gemini-2.5-pro",
        ModelPricing::new(2.0, 12.0, 0.25, 18.0, 2.0),
    ),
    (
        "gemini-3-flash",
        ModelPricing::new(0.5, 3.0, 0.03, 4.5, 0.5),
    ),
    (
        "gemini-3-flash-agent",
        ModelPricing::new(0.5, 3.0, 0.03, 4.5, 0.5),
    ),
    (
        "gemini-3-flash-preview",
        ModelPricing::new(0.5, 3.0, 0.03, 4.5, 0.5),
    ),
    (
        "gemini-3-pro-preview",
        ModelPricing::new(2.0, 12.0, 0.25, 18.0, 2.0),
    ),
    (
        "gemini-3.1-pro-high",
        ModelPricing::new(4.0, 18.0, 0.5, 27.0, 4.0),
    ),
    (
        "gemini-3.1-pro-low",
        ModelPricing::new(2.0, 12.0, 0.25, 18.0, 2.0),
    ),
    (
        "gemini-3.5-flash-extra-low",
        ModelPricing::new(0.5, 3.0, 0.03, 4.5, 0.5),
    ),
    (
        "gemini-3.5-flash-high",
        ModelPricing::new(0.5, 3.0, 0.03, 4.5, 0.5),
    ),
    (
        "gemini-3.5-flash-lite",
        ModelPricing::new(0.3, 2.5, 0.03, 3.75, 0.375),
    ),
    (
        "gemini-3.5-flash-low",
        ModelPricing::new(0.5, 3.0, 0.03, 4.5, 0.5),
    ),
    (
        "gemini-3.6-flash",
        ModelPricing::new(1.5, 7.5, 0.15, 11.25, 1.875),
    ),
    (
        "gemini-3.6-flash-high",
        ModelPricing::new(1.5, 7.5, 0.15, 11.25, 1.875),
    ),
    (
        "gemini-3.6-flash-low",
        ModelPricing::new(1.5, 7.5, 0.15, 11.25, 1.875),
    ),
    (
        "gemini-3.6-flash-medium",
        ModelPricing::new(1.5, 7.5, 0.15, 11.25, 1.875),
    ),
    (
        "gemini-3.7-flash",
        ModelPricing::new(1.5, 7.5, 0.15, 11.25, 1.875),
    ),
    (
        "gemini-3.7-flash-high",
        ModelPricing::new(1.5, 7.5, 0.15, 11.25, 1.875),
    ),
    (
        "gemini-3.7-flash-low",
        ModelPricing::new(1.5, 7.5, 0.15, 11.25, 1.875),
    ),
    (
        "gemini-3.7-flash-medium",
        ModelPricing::new(1.5, 7.5, 0.15, 11.25, 1.875),
    ),
    (
        "gemini-3.8-flash",
        ModelPricing::new(1.5, 7.5, 0.15, 11.25, 1.875),
    ),
    (
        "gemini-3.8-flash-high",
        ModelPricing::new(1.5, 7.5, 0.15, 11.25, 1.875),
    ),
    (
        "gemini-3.8-flash-low",
        ModelPricing::new(1.5, 7.5, 0.15, 11.25, 1.875),
    ),
    (
        "gemini-3.8-flash-medium",
        ModelPricing::new(1.5, 7.5, 0.15, 11.25, 1.875),
    ),
    (
        "gemini-4-argon",
        ModelPricing::new(2.0, 10.0, 0.1, 10.0, 0.1875),
    ),
    (
        "gemini-4-argon-high",
        ModelPricing::new(2.0, 10.0, 0.1, 10.0, 0.1875),
    ),
    (
        "gemini-4-argon-low",
        ModelPricing::new(2.0, 10.0, 0.1, 10.0, 0.1875),
    ),
    (
        "gemini-4-argon-medium",
        ModelPricing::new(2.0, 10.0, 0.1, 10.0, 0.1875),
    ),
    (
        "gemini-4-hydrogen",
        ModelPricing::new(4.0, 20.0, 0.2, 20.0, 0.375),
    ),
    (
        "gemini-4-hydrogen-high",
        ModelPricing::new(4.0, 20.0, 0.2, 20.0, 0.375),
    ),
    (
        "gemini-4-hydrogen-low",
        ModelPricing::new(4.0, 20.0, 0.2, 20.0, 0.375),
    ),
    (
        "gemini-4-hydrogen-medium",
        ModelPricing::new(4.0, 20.0, 0.2, 20.0, 0.375),
    ),
    (
        "gemini-4-hydrogen-xhigh",
        ModelPricing::new(4.0, 20.0, 0.2, 20.0, 0.375),
    ),
    (
        "gemini-helium",
        ModelPricing::new(1.5, 7.5, 0.075, 7.5, 0.140625),
    ),
    (
        "gemini-helium-high",
        ModelPricing::new(1.5, 7.5, 0.075, 7.5, 0.140625),
    ),
    (
        "gemini-helium-low",
        ModelPricing::new(1.5, 7.5, 0.075, 7.5, 0.140625),
    ),
    (
        "gemini-helium-medium",
        ModelPricing::new(1.5, 7.5, 0.075, 7.5, 0.140625),
    ),
    (
        "gemini-helium-xhigh",
        ModelPricing::new(1.5, 7.5, 0.075, 7.5, 0.140625),
    ),
    (
        "gemini-pro-agent",
        ModelPricing::new(4.0, 18.0, 0.5, 27.0, 4.0),
    ),
    ("glm-4.6", ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5)),
    ("glm-4.6v", ModelPricing::new(0.75, 3.0, 0.375, 4.5, 0.75)),
    ("glm-4.7", ModelPricing::new(0.75, 3.0, 0.375, 4.5, 0.75)),
    ("glm-5", ModelPricing::new(1.0, 4.0, 0.5, 6.0, 1.0)),
    (
        "gpt-3.5-turbo",
        ModelPricing::new(0.5, 1.5, 0.25, 2.25, 0.5),
    ),
    ("gpt-4", ModelPricing::new(2.5, 10.0, 1.25, 15.0, 2.5)),
    (
        "gpt-4-turbo",
        ModelPricing::new(10.0, 30.0, 5.0, 45.0, 10.0),
    ),
    ("gpt-4.1", ModelPricing::new(2.5, 10.0, 1.25, 15.0, 2.5)),
    ("gpt-4o", ModelPricing::new(2.5, 10.0, 1.25, 15.0, 2.5)),
    (
        "gpt-4o-mini",
        ModelPricing::new(0.15, 0.6, 0.075, 0.9, 0.15),
    ),
    ("gpt-5", ModelPricing::new(1.25, 10.0, 0.625, 10.0, 1.25)),
    (
        "gpt-5-codex",
        ModelPricing::new(1.25, 10.0, 0.625, 10.0, 1.25),
    ),
    ("gpt-5-mini", ModelPricing::new(0.25, 2.0, 0.125, 2.0, 0.25)),
    ("gpt-5.1", ModelPricing::new(1.25, 10.0, 0.625, 10.0, 1.25)),
    (
        "gpt-5.1-codex",
        ModelPricing::new(1.25, 10.0, 0.625, 10.0, 1.25),
    ),
    (
        "gpt-5.1-codex-max",
        ModelPricing::new(8.0, 32.0, 4.0, 48.0, 8.0),
    ),
    (
        "gpt-5.1-codex-mini",
        ModelPricing::new(1.5, 6.0, 0.75, 9.0, 1.5),
    ),
    (
        "gpt-5.1-codex-mini-high",
        ModelPricing::new(2.0, 8.0, 1.0, 12.0, 2.0),
    ),
    ("gpt-5.2", ModelPricing::new(1.75, 14.0, 0.175, 14.0, 1.75)),
    (
        "gpt-5.2-codex",
        ModelPricing::new(1.75, 14.0, 0.175, 14.0, 1.75),
    ),
    (
        "gpt-5.3-codex",
        ModelPricing::new(1.75, 14.0, 0.175, 14.0, 1.75),
    ),
    (
        "gpt-5.3-codex-spark",
        ModelPricing::new(3.0, 12.0, 0.3, 12.0, 3.0),
    ),
    ("gpt-5.6", ModelPricing::new(2.5, 15.0, 0.25, 15.0, 2.5)),
    ("gpt-5.6-luna", ModelPricing::new(1.0, 6.0, 0.1, 6.0, 1.0)),
    ("gpt-5.6-sol", ModelPricing::new(5.0, 30.0, 0.5, 30.0, 5.0)),
    (
        "gpt-5.6-terra",
        ModelPricing::new(2.5, 15.0, 0.25, 15.0, 2.5),
    ),
    (
        "gpt-6-astra",
        ModelPricing::new(10.0, 50.0, 1.0, 50.0, 12.5)
            .with_long_context(LongContextPricing::new(272000, 20.0, 75.0, 2.0, 75.0, 25.0)),
    ),
    (
        "gpt-6-luna",
        ModelPricing::new(0.1, 0.5, 0.01, 0.5, 0.125)
            .with_long_context(LongContextPricing::new(272000, 0.2, 0.75, 0.02, 0.75, 0.25)),
    ),
    (
        "gpt-6-sol",
        ModelPricing::new(2.0, 10.0, 0.2, 10.0, 2.5)
            .with_long_context(LongContextPricing::new(272000, 4.0, 15.0, 0.4, 15.0, 5.0)),
    ),
    (
        "gpt-6.1-sol",
        ModelPricing::new(2.0, 10.0, 0.1, 10.0, 2.5)
            .with_long_context(LongContextPricing::new(272000, 4.0, 15.0, 0.2, 15.0, 5.0)),
    ),
    (
        "gpt-6.1-terra",
        ModelPricing::new(1.0, 5.0, 0.05, 5.0, 1.25)
            .with_long_context(LongContextPricing::new(272000, 2.0, 7.5, 0.1, 7.5, 2.5)),
    ),
    (
        "gpt-6.2-astra",
        ModelPricing::new(8.0, 40.0, 0.4, 40.0, 10.0)
            .with_long_context(LongContextPricing::new(272000, 16.0, 60.0, 0.8, 60.0, 20.0)),
    ),
    (
        "gpt-6.2-sol",
        ModelPricing::new(2.0, 10.0, 0.1, 10.0, 2.5)
            .with_long_context(LongContextPricing::new(272000, 4.0, 15.0, 0.2, 15.0, 5.0)),
    ),
    (
        "gpt-6.3-astra",
        ModelPricing::new(8.0, 40.0, 0.4, 40.0, 10.0)
            .with_long_context(LongContextPricing::new(272000, 16.0, 60.0, 0.8, 60.0, 20.0)),
    ),
    (
        "gpt-oss-120b-medium",
        ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5),
    ),
    (
        "grok-code-fast-1",
        ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5),
    ),
    ("k3", ModelPricing::new(3.0, 15.0, 0.3, 15.0, 3.0)),
    (
        "kimi-for-coding",
        ModelPricing::new(0.95, 4.0, 0.19, 4.0, 0.95),
    ),
    (
        "kimi-for-coding-highspeed",
        ModelPricing::new(1.9, 8.0, 0.38, 8.0, 1.9),
    ),
    ("kimi-k2", ModelPricing::new(1.0, 4.0, 0.5, 6.0, 1.0)),
    (
        "kimi-k2-thinking",
        ModelPricing::new(1.5, 6.0, 0.75, 9.0, 1.5),
    ),
    ("kimi-k2.5", ModelPricing::new(1.2, 4.8, 0.6, 7.2, 1.2)),
    (
        "kimi-k2.5-thinking",
        ModelPricing::new(1.8, 7.2, 0.9, 10.8, 1.8),
    ),
    ("kimi-k2.6", ModelPricing::new(1.0, 4.0, 0.5, 6.0, 1.0)),
    (
        "kimi-k2.7-code",
        ModelPricing::new(0.95, 4.0, 0.19, 4.0, 0.95),
    ),
    (
        "kimi-k2.7-code-highspeed",
        ModelPricing::new(1.9, 8.0, 0.38, 8.0, 1.9),
    ),
    ("kimi-k3", ModelPricing::new(3.0, 15.0, 0.3, 15.0, 3.0)),
    (
        "kimi-k3.1-pro",
        ModelPricing::new(2.0, 10.0, 0.2, 10.0, 2.0),
    ),
    ("kimi-latest", ModelPricing::new(1.0, 4.0, 0.5, 6.0, 1.0)),
    ("minimax-m2.1", ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5)),
    ("minimax-m2.5", ModelPricing::new(0.6, 2.4, 0.3, 3.6, 0.6)),
    (
        "ministral-3b-latest",
        ModelPricing::new(0.04, 0.04, 0.0, 0.0, 0.0),
    ),
    (
        "ministral-8b-latest",
        ModelPricing::new(0.1, 0.1, 0.0, 0.0, 0.0),
    ),
    ("mistral-embed", ModelPricing::new(0.1, 0.0, 0.0, 0.0, 0.0)),
    (
        "mistral-large-latest",
        ModelPricing::new(2.0, 6.0, 0.0, 0.0, 0.0),
    ),
    (
        "mistral-medium-latest",
        ModelPricing::new(2.7, 8.1, 0.0, 0.0, 0.0),
    ),
    (
        "mistral-moderation-latest",
        ModelPricing::new(0.1, 0.1, 0.0, 0.0, 0.0),
    ),
    (
        "mistral-saba-latest",
        ModelPricing::new(0.2, 0.6, 0.0, 0.0, 0.0),
    ),
    (
        "mistral-small-latest",
        ModelPricing::new(0.1, 0.3, 0.0, 0.0, 0.0),
    ),
    ("o1", ModelPricing::new(15.0, 60.0, 7.5, 90.0, 15.0)),
    ("o1-mini", ModelPricing::new(3.0, 12.0, 1.5, 18.0, 3.0)),
    (
        "oswe-vscode-prime",
        ModelPricing::new(1.0, 4.0, 0.5, 6.0, 1.0),
    ),
    (
        "pixtral-12b-2409",
        ModelPricing::new(0.15, 0.15, 0.0, 0.0, 0.0),
    ),
    (
        "pixtral-large-latest",
        ModelPricing::new(2.0, 6.0, 0.0, 0.0, 0.0),
    ),
    (
        "qwen3-coder-flash",
        ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5),
    ),
    (
        "qwen3-coder-plus",
        ModelPricing::new(1.0, 4.0, 0.5, 6.0, 1.0),
    ),
    ("vision-model", ModelPricing::new(1.5, 6.0, 0.75, 9.0, 1.5)),
];

/// Provider-specific rows (239), sorted by provider/model.
pub(super) static PROVIDER_PRICING: &[(&str, &str, ModelPricing)] = &[
    (
        "br",
        "us.anthropic.claude-3-haiku-20240307-v1:0",
        ModelPricing::new(0.8, 4.0, 0.08, 0.0, 1.0),
    ),
    (
        "br",
        "us.anthropic.claude-fable-5",
        ModelPricing::new(10.0, 50.0, 1.0, 0.0, 12.5),
    ),
    (
        "br",
        "us.anthropic.claude-opus-4-1-20250805-v1:0",
        ModelPricing::new(15.0, 75.0, 1.5, 0.0, 18.75),
    ),
    (
        "br",
        "us.anthropic.claude-opus-4-5-20251101-v1:0",
        ModelPricing::new(5.0, 25.0, 0.5, 0.0, 6.25),
    ),
    (
        "br",
        "us.anthropic.claude-opus-4-7",
        ModelPricing::new(5.0, 25.0, 0.5, 0.0, 6.25),
    ),
    (
        "br",
        "us.anthropic.claude-opus-4-8",
        ModelPricing::new(5.0, 25.0, 0.5, 0.0, 6.25),
    ),
    (
        "br",
        "us.anthropic.claude-opus-5",
        ModelPricing::new(5.0, 25.0, 0.5, 0.0, 6.25),
    ),
    (
        "br",
        "us.anthropic.claude-sonnet-4-20250514-v1:0",
        ModelPricing::new(3.0, 15.0, 0.3, 0.0, 3.75),
    ),
    (
        "br",
        "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        ModelPricing::new(3.0, 15.0, 0.3, 0.0, 3.75),
    ),
    (
        "br",
        "us.anthropic.claude-sonnet-4-6",
        ModelPricing::new(3.0, 15.0, 0.3, 0.0, 3.75),
    ),
    (
        "br",
        "us.anthropic.claude-sonnet-5",
        ModelPricing::new(3.0, 15.0, 0.3, 0.0, 3.75),
    ),
    (
        "brx",
        "global.xai.grok-4.6",
        ModelPricing::new(3.0, 15.0, 0.75, 0.0, 0.0),
    ),
    (
        "brx",
        "us.xai.grok-4.6",
        ModelPricing::new(3.0, 15.0, 0.75, 0.0, 0.0),
    ),
    (
        "cmc",
        "Qwen/Qwen3.8-Flash",
        ModelPricing::new(0.16, 0.47, 0.016, 0.0, 0.0),
    ),
    (
        "cmc",
        "claude-sonnet-5",
        ModelPricing::new(2.0, 10.0, 0.2, 0.0, 2.5),
    ),
    (
        "cmc",
        "claude-sonnet-5-5",
        ModelPricing::new(2.0, 10.0, 0.2, 0.0, 2.5),
    ),
    (
        "cmc",
        "deepseek/deepseek-v4-flash",
        ModelPricing::new(0.15, 0.6, 0.003, 0.0, 0.0),
    ),
    (
        "cmc",
        "deepseek/deepseek-v4-pro",
        ModelPricing::new(0.66, 1.98, 0.022, 0.0, 0.0),
    ),
    (
        "commandcode",
        "MiniMaxAI/MiniMax-M2.5",
        ModelPricing::new(0.3, 1.2, 0.03, 0.0, 0.0),
    ),
    (
        "commandcode",
        "MiniMaxAI/MiniMax-M2.7",
        ModelPricing::new(0.3, 1.2, 0.06, 0.0, 0.0),
    ),
    (
        "commandcode",
        "MiniMaxAI/MiniMax-M3",
        ModelPricing::new(0.3, 1.2, 0.06, 0.0, 0.0),
    ),
    (
        "commandcode",
        "Qwen/Qwen3.8-27B",
        ModelPricing::new(0.4, 3.0, 0.04, 0.0, 0.0),
    ),
    (
        "commandcode",
        "Qwen/Qwen3.8-Flash",
        ModelPricing::new(0.16, 0.47, 0.016, 0.0, 0.0),
    ),
    (
        "commandcode",
        "Qwen/Qwen3.8-Max",
        ModelPricing::new(2.0, 6.0, 0.25, 0.0, 2.5),
    ),
    (
        "commandcode",
        "Qwen/Qwen3.8-Omni-Flash",
        ModelPricing::new(0.15, 0.47, 0.016, 0.0, 0.0),
    ),
    (
        "commandcode",
        "claude-fable-5",
        ModelPricing::new(10.0, 50.0, 1.0, 0.0, 12.5),
    ),
    (
        "commandcode",
        "claude-fable-5-1",
        ModelPricing::new(10.0, 50.0, 1.0, 0.0, 12.5),
    ),
    (
        "commandcode",
        "claude-haiku-4-5-20251001",
        ModelPricing::new(1.0, 5.0, 0.1, 0.0, 1.25),
    ),
    (
        "commandcode",
        "claude-opus-4-7",
        ModelPricing::new(5.0, 25.0, 0.5, 0.0, 6.25),
    ),
    (
        "commandcode",
        "claude-opus-4-8",
        ModelPricing::new(5.0, 25.0, 0.5, 0.0, 6.25),
    ),
    (
        "commandcode",
        "claude-opus-5",
        ModelPricing::new(5.0, 25.0, 0.5, 0.0, 6.25),
    ),
    (
        "commandcode",
        "claude-opus-5-5",
        ModelPricing::new(4.0, 20.0, 0.2, 0.0, 5.0),
    ),
    (
        "commandcode",
        "claude-sonnet-4-6",
        ModelPricing::new(3.0, 15.0, 0.3, 0.0, 3.75),
    ),
    (
        "commandcode",
        "claude-sonnet-5",
        ModelPricing::new(2.0, 10.0, 0.2, 0.0, 2.5),
    ),
    (
        "commandcode",
        "claude-sonnet-5-5",
        ModelPricing::new(2.0, 10.0, 0.2, 0.0, 2.5),
    ),
    (
        "commandcode",
        "deepseek/deepseek-v4-flash",
        ModelPricing::new(0.15, 0.6, 0.003, 0.0, 0.0),
    ),
    (
        "commandcode",
        "deepseek/deepseek-v4-flash-fast",
        ModelPricing::new(0.28, 0.56, 0.07, 0.0, 0.0),
    ),
    (
        "commandcode",
        "deepseek/deepseek-v4-flash-vision-exp",
        ModelPricing::new(0.15, 0.6, 0.003, 0.0, 0.0),
    ),
    (
        "commandcode",
        "deepseek/deepseek-v4-pro",
        ModelPricing::new(0.66, 1.98, 0.022, 0.0, 0.0),
    ),
    (
        "commandcode",
        "deepseek/deepseek-v4.1-flash",
        ModelPricing::new(0.15, 0.6, 0.003, 0.0, 0.0),
    ),
    (
        "commandcode",
        "deepseek/deepseek-v4.1-flash-fast",
        ModelPricing::new(0.16, 0.58, 0.016, 0.0, 0.0),
    ),
    (
        "commandcode",
        "moonshotai/Kimi-K2.5",
        ModelPricing::new(0.6, 3.0, 0.1, 0.0, 0.0),
    ),
    (
        "commandcode",
        "moonshotai/Kimi-K2.6",
        ModelPricing::new(0.95, 4.0, 0.16, 0.0, 0.0),
    ),
    (
        "commandcode",
        "moonshotai/Kimi-K2.7-Code",
        ModelPricing::new(0.95, 4.0, 0.19, 0.0, 0.0),
    ),
    (
        "commandcode",
        "moonshotai/Kimi-K2.7-Code-Highspeed",
        ModelPricing::new(1.9, 8.0, 0.38, 0.0, 0.0),
    ),
    (
        "commandcode",
        "moonshotai/Kimi-K3",
        ModelPricing::new(3.0, 15.0, 0.3, 0.0, 0.0),
    ),
    (
        "commandcode",
        "nvidia/nemotron-3-ultra-550b-a55b",
        ModelPricing::new(0.6, 2.4, 0.12, 0.0, 0.0),
    ),
    (
        "commandcode",
        "stepfun/Step-3.5-Flash",
        ModelPricing::new(0.09, 0.3, 0.02, 0.0, 0.0),
    ),
    (
        "commandcode",
        "stepfun/Step-3.7-Flash",
        ModelPricing::new(0.2, 1.15, 0.04, 0.0, 0.0),
    ),
    (
        "commandcode",
        "stepfun/Step-5-Preview",
        ModelPricing::new(1.0, 2.7, 0.05, 0.0, 0.0),
    ),
    (
        "commandcode",
        "typesafe/jev",
        ModelPricing::new(0.042, 0.0, 0.0, 0.0, 0.0),
    ),
    (
        "commandcode",
        "z-ai/glm-5.3-flash",
        ModelPricing::new(0.15, 0.5, 0.03, 0.0, 0.0),
    ),
    (
        "commandcode",
        "z-ai/glm-5.3-flashx",
        ModelPricing::new(0.37, 1.25, 0.075, 0.0, 0.0),
    ),
    (
        "commandcode",
        "zai-org/GLM-5",
        ModelPricing::new(1.0, 3.2, 0.2, 0.0, 0.0),
    ),
    (
        "commandcode",
        "zai-org/GLM-5.1",
        ModelPricing::new(1.4, 4.4, 0.26, 0.0, 0.0),
    ),
    (
        "commandcode",
        "zai-org/GLM-5.2",
        ModelPricing::new(1.4, 4.4, 0.26, 0.0, 0.0),
    ),
    (
        "commandcode",
        "zai-org/GLM-5.2-Fast",
        ModelPricing::new(3.0, 10.25, 0.5, 0.0, 0.0),
    ),
    (
        "commandcode",
        "zai-org/GLM-5.3",
        ModelPricing::new(1.4, 4.4, 0.26, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "MiniMaxAI/MiniMax-M2.5",
        ModelPricing::new(0.3, 1.2, 0.03, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "MiniMaxAI/MiniMax-M2.7",
        ModelPricing::new(0.3, 1.2, 0.06, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "MiniMaxAI/MiniMax-M3",
        ModelPricing::new(0.3, 1.2, 0.06, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "Qwen/Qwen3.8-27B",
        ModelPricing::new(0.4, 3.0, 0.04, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "Qwen/Qwen3.8-Flash",
        ModelPricing::new(0.16, 0.47, 0.016, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "Qwen/Qwen3.8-Max",
        ModelPricing::new(2.0, 6.0, 0.25, 0.0, 2.5),
    ),
    (
        "commandcode-goat",
        "Qwen/Qwen3.8-Omni-Flash",
        ModelPricing::new(0.15, 0.47, 0.016, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "claude-fable-5",
        ModelPricing::new(10.0, 50.0, 1.0, 0.0, 12.5),
    ),
    (
        "commandcode-goat",
        "claude-fable-5-1",
        ModelPricing::new(10.0, 50.0, 1.0, 0.0, 12.5),
    ),
    (
        "commandcode-goat",
        "claude-haiku-4-5-20251001",
        ModelPricing::new(1.0, 5.0, 0.1, 0.0, 1.25),
    ),
    (
        "commandcode-goat",
        "claude-opus-4-7",
        ModelPricing::new(5.0, 25.0, 0.5, 0.0, 6.25),
    ),
    (
        "commandcode-goat",
        "claude-opus-4-8",
        ModelPricing::new(5.0, 25.0, 0.5, 0.0, 6.25),
    ),
    (
        "commandcode-goat",
        "claude-opus-5",
        ModelPricing::new(5.0, 25.0, 0.5, 0.0, 6.25),
    ),
    (
        "commandcode-goat",
        "claude-opus-5-5",
        ModelPricing::new(4.0, 20.0, 0.2, 0.0, 5.0),
    ),
    (
        "commandcode-goat",
        "claude-sonnet-4-6",
        ModelPricing::new(3.0, 15.0, 0.3, 0.0, 3.75),
    ),
    (
        "commandcode-goat",
        "claude-sonnet-5",
        ModelPricing::new(2.0, 10.0, 0.2, 0.0, 2.5),
    ),
    (
        "commandcode-goat",
        "claude-sonnet-5-5",
        ModelPricing::new(2.0, 10.0, 0.2, 0.0, 2.5),
    ),
    (
        "commandcode-goat",
        "deepseek/deepseek-v4-flash",
        ModelPricing::new(0.15, 0.6, 0.003, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "deepseek/deepseek-v4-flash-fast",
        ModelPricing::new(0.28, 0.56, 0.07, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "deepseek/deepseek-v4-flash-vision-exp",
        ModelPricing::new(0.15, 0.6, 0.003, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "deepseek/deepseek-v4-pro",
        ModelPricing::new(0.66, 1.98, 0.022, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "deepseek/deepseek-v4.1-flash",
        ModelPricing::new(0.15, 0.6, 0.003, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "deepseek/deepseek-v4.1-flash-fast",
        ModelPricing::new(0.16, 0.58, 0.016, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "moonshotai/Kimi-K2.5",
        ModelPricing::new(0.6, 3.0, 0.1, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "moonshotai/Kimi-K2.6",
        ModelPricing::new(0.95, 4.0, 0.16, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "moonshotai/Kimi-K2.7-Code",
        ModelPricing::new(0.95, 4.0, 0.19, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "moonshotai/Kimi-K2.7-Code-Highspeed",
        ModelPricing::new(1.9, 8.0, 0.38, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "moonshotai/Kimi-K3",
        ModelPricing::new(3.0, 15.0, 0.3, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "nvidia/nemotron-3-ultra-550b-a55b",
        ModelPricing::new(0.6, 2.4, 0.12, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "stepfun/Step-3.5-Flash",
        ModelPricing::new(0.09, 0.3, 0.02, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "stepfun/Step-3.7-Flash",
        ModelPricing::new(0.2, 1.15, 0.04, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "stepfun/Step-5-Preview",
        ModelPricing::new(1.0, 2.7, 0.05, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "typesafe/jev",
        ModelPricing::new(0.042, 0.0, 0.0, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "z-ai/glm-5.3-flash",
        ModelPricing::new(0.15, 0.5, 0.03, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "z-ai/glm-5.3-flashx",
        ModelPricing::new(0.37, 1.25, 0.075, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "zai-org/GLM-5",
        ModelPricing::new(1.0, 3.2, 0.2, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "zai-org/GLM-5.1",
        ModelPricing::new(1.4, 4.4, 0.26, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "zai-org/GLM-5.2",
        ModelPricing::new(1.4, 4.4, 0.26, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "zai-org/GLM-5.2-Fast",
        ModelPricing::new(3.0, 10.25, 0.5, 0.0, 0.0),
    ),
    (
        "commandcode-goat",
        "zai-org/GLM-5.3",
        ModelPricing::new(1.4, 4.4, 0.26, 0.0, 0.0),
    ),
    (
        "gh",
        "gpt-5.3-codex",
        ModelPricing::new(1.75, 14.0, 0.175, 14.0, 1.75),
    ),
    (
        "minimax",
        "MiniMax-M4",
        ModelPricing::new(0.80, 3.10, 0.05, 3.10, 0.0),
    ),
    (
        "minimax-cn",
        "MiniMax-M4",
        ModelPricing::new(0.80, 3.10, 0.05, 3.10, 0.0),
    ),
    (
        "mistral",
        "codestral-latest",
        ModelPricing::new(0.3, 0.9, 0.0, 0.0, 0.0),
    ),
    (
        "mistral",
        "codestral-mamba-latest",
        ModelPricing::new(0.15, 0.15, 0.0, 0.0, 0.0),
    ),
    (
        "mistral",
        "ministral-3b-latest",
        ModelPricing::new(0.04, 0.04, 0.0, 0.0, 0.0),
    ),
    (
        "mistral",
        "ministral-8b-latest",
        ModelPricing::new(0.1, 0.1, 0.0, 0.0, 0.0),
    ),
    (
        "mistral",
        "mistral-embed",
        ModelPricing::new(0.1, 0.0, 0.0, 0.0, 0.0),
    ),
    (
        "mistral",
        "mistral-large-latest",
        ModelPricing::new(2.0, 6.0, 0.0, 0.0, 0.0),
    ),
    (
        "mistral",
        "mistral-medium-latest",
        ModelPricing::new(2.7, 8.1, 0.0, 0.0, 0.0),
    ),
    (
        "mistral",
        "mistral-moderation-latest",
        ModelPricing::new(0.1, 0.1, 0.0, 0.0, 0.0),
    ),
    (
        "mistral",
        "mistral-saba-latest",
        ModelPricing::new(0.2, 0.6, 0.0, 0.0, 0.0),
    ),
    (
        "mistral",
        "mistral-small-latest",
        ModelPricing::new(0.1, 0.3, 0.0, 0.0, 0.0),
    ),
    (
        "mistral",
        "pixtral-12b-2409",
        ModelPricing::new(0.15, 0.15, 0.0, 0.0, 0.0),
    ),
    (
        "mistral",
        "pixtral-large-latest",
        ModelPricing::new(2.0, 6.0, 0.0, 0.0, 0.0),
    ),
    (
        "nous",
        "meituan/longcat-2.0:free",
        ModelPricing::new(0.0, 0.0, 0.0, 0.0, 0.0),
    ),
    (
        "nous",
        "meituan/longcat-2.5-preview:free",
        ModelPricing::new(0.0, 0.0, 0.0, 0.0, 0.0),
    ),
    (
        "nous",
        "poolside/laguna-s-2.1:free",
        ModelPricing::new(0.0, 0.0, 0.0, 0.0, 0.0),
    ),
    (
        "nous",
        "poolside/laguna-xs-2.1:free",
        ModelPricing::new(0.0, 0.0, 0.0, 0.0, 0.0),
    ),
    (
        "nous",
        "stealth/missingno",
        ModelPricing::new(0.0, 0.0, 0.0, 0.0, 0.0),
    ),
    (
        "nous",
        "stepfun/step-3.7-flash:free",
        ModelPricing::new(0.0, 0.0, 0.0, 0.0, 0.0),
    ),
    (
        "nous",
        "stepfun/step-5-preview:free",
        ModelPricing::new(0.0, 0.0, 0.0, 0.0, 0.0),
    ),
    (
        "nous",
        "upstage/solar-mini4:free",
        ModelPricing::new(0.0, 0.0, 0.0, 0.0, 0.0),
    ),
    (
        "tokenrouter",
        "MiniMax-M3",
        ModelPricing::new(0.3, 1.2, 0.06, 1.2, 0.0),
    ),
    (
        "tokenrouter",
        "anthropic/claude-fable-5",
        ModelPricing::new(10.0, 50.0, 1.0, 50.0, 12.5),
    ),
    (
        "tokenrouter",
        "anthropic/claude-haiku-4.5",
        ModelPricing::new(1.0, 5.0, 0.1, 5.0, 1.25),
    ),
    (
        "tokenrouter",
        "anthropic/claude-opus-4.5",
        ModelPricing::new(5.0, 25.0, 0.5, 25.0, 6.25),
    ),
    (
        "tokenrouter",
        "anthropic/claude-opus-4.6",
        ModelPricing::new(5.0, 25.0, 0.5, 25.0, 6.25),
    ),
    (
        "tokenrouter",
        "anthropic/claude-opus-4.7",
        ModelPricing::new(5.0, 25.0, 0.5, 25.0, 6.25),
    ),
    (
        "tokenrouter",
        "anthropic/claude-opus-4.7-fast",
        ModelPricing::new(30.0, 150.0, 3.0, 150.0, 0.0),
    ),
    (
        "tokenrouter",
        "anthropic/claude-opus-4.8",
        ModelPricing::new(5.0, 25.0, 0.5, 25.0, 6.25),
    ),
    (
        "tokenrouter",
        "anthropic/claude-opus-4.8-fast",
        ModelPricing::new(10.0, 50.0, 1.0, 50.0, 12.5),
    ),
    (
        "tokenrouter",
        "anthropic/claude-opus-5",
        ModelPricing::new(5.0, 25.0, 0.5, 25.0, 6.25),
    ),
    (
        "tokenrouter",
        "anthropic/claude-opus-5-fast",
        ModelPricing::new(10.0, 50.0, 1.0, 50.0, 12.5),
    ),
    (
        "tokenrouter",
        "anthropic/claude-sonnet-4",
        ModelPricing::new(3.0, 15.0, 0.3, 15.0, 3.75),
    ),
    (
        "tokenrouter",
        "anthropic/claude-sonnet-4.5",
        ModelPricing::new(3.0, 15.0, 0.3, 15.0, 3.75),
    ),
    (
        "tokenrouter",
        "anthropic/claude-sonnet-4.6",
        ModelPricing::new(3.0, 15.0, 0.3, 15.0, 3.75),
    ),
    (
        "tokenrouter",
        "anthropic/claude-sonnet-5",
        ModelPricing::new(2.0, 10.0, 0.2, 10.0, 2.5),
    ),
    (
        "tokenrouter",
        "claude-opus-4-8-m-aws",
        ModelPricing::new(5.0, 25.0, 0.5, 25.0, 6.25),
    ),
    (
        "tokenrouter",
        "deepseek/deepseek-v3.2",
        ModelPricing::new(0.26, 0.38, 0.13, 0.38, 0.0),
    ),
    (
        "tokenrouter",
        "deepseek/deepseek-v4-flash",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.0),
    ),
    (
        "tokenrouter",
        "deepseek/deepseek-v4-flash-0731",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.0),
    ),
    (
        "tokenrouter",
        "deepseek/deepseek-v4-pro",
        ModelPricing::new(0.435, 0.87, 0.003625, 0.87, 0.0),
    ),
    (
        "tokenrouter",
        "ex/gpt-5.4",
        ModelPricing::new(2.5, 15.0, 0.25, 15.0, 0.0),
    ),
    (
        "tokenrouter",
        "google/gemini-2.5-flash-image",
        ModelPricing::new(0.3, 2.5, 0.0, 2.5, 0.0),
    ),
    (
        "tokenrouter",
        "google/gemini-3-flash-preview",
        ModelPricing::new(0.5, 3.0, 0.05, 3.0, 0.08333),
    ),
    (
        "tokenrouter",
        "google/gemini-3-pro-image-preview",
        ModelPricing::new(2.0, 12.0, 0.0, 12.0, 0.0),
    ),
    (
        "tokenrouter",
        "google/gemini-3.1-flash-image-preview",
        ModelPricing::new(0.5, 3.0, 0.0, 3.0, 0.0),
    ),
    (
        "tokenrouter",
        "google/gemini-3.1-flash-lite-image",
        ModelPricing::new(0.25, 1.5, 0.0, 1.5, 0.0),
    ),
    (
        "tokenrouter",
        "google/gemini-3.1-pro-preview",
        ModelPricing::new(2.0, 12.0, 0.2, 12.0, 0.375),
    ),
    (
        "tokenrouter",
        "google/gemini-3.5-flash",
        ModelPricing::new(1.5, 9.0, 0.15, 9.0, 0.08333),
    ),
    (
        "tokenrouter",
        "google/gemini-3.5-flash-lite",
        ModelPricing::new(0.3, 2.5, 0.03, 2.5, 0.08333),
    ),
    (
        "tokenrouter",
        "google/gemini-3.6-flash",
        ModelPricing::new(1.5, 7.5, 0.15, 7.5, 0.08333),
    ),
    (
        "tokenrouter",
        "google/gemini-embedding-2",
        ModelPricing::new(1.0, 6.0, 0.1, 6.0, 0.0),
    ),
    (
        "tokenrouter",
        "google/gemma-4-26b-a4b-it",
        ModelPricing::new(0.06, 0.33, 0.0, 0.33, 0.0),
    ),
    (
        "tokenrouter",
        "kling-3.0-turbo",
        ModelPricing::new(2.1, 2.1, 0.0, 2.1, 0.0),
    ),
    (
        "tokenrouter",
        "microsoft/mai-image-2.5",
        ModelPricing::new(5.0, 47.0, 0.0, 47.0, 0.0),
    ),
    (
        "tokenrouter",
        "minimax/minimax-m2-her",
        ModelPricing::new(0.3, 1.2, 0.03, 1.2, 0.0),
    ),
    (
        "tokenrouter",
        "minimax/minimax-m2.1",
        ModelPricing::new(0.3, 1.2, 0.03, 1.2, 0.0),
    ),
    (
        "tokenrouter",
        "minimax/minimax-m2.1-highspeed",
        ModelPricing::new(0.6, 2.4, 0.06, 2.4, 0.0),
    ),
    (
        "tokenrouter",
        "minimax/minimax-m2.5",
        ModelPricing::new(0.3, 1.2, 0.03, 1.2, 0.0),
    ),
    (
        "tokenrouter",
        "minimax/minimax-m2.7",
        ModelPricing::new(0.3, 1.2, 0.06, 1.2, 0.0),
    ),
    (
        "tokenrouter",
        "minimax/minimax-m2.7-highspeed",
        ModelPricing::new(0.6, 2.4, 0.06, 2.4, 0.0),
    ),
    (
        "tokenrouter",
        "miromind/mirothinker-1-7-deepresearch",
        ModelPricing::new(4.0, 25.0, 0.0, 25.0, 0.0),
    ),
    (
        "tokenrouter",
        "miromind/mirothinker-1-7-deepresearch-mini",
        ModelPricing::new(1.25, 10.0, 0.0, 10.0, 0.0),
    ),
    (
        "tokenrouter",
        "mistralai/devstral-2512",
        ModelPricing::new(0.4, 2.0, 0.04, 2.0, 0.0),
    ),
    (
        "tokenrouter",
        "mistralai/mistral-medium-3-5",
        ModelPricing::new(1.5, 7.5, 0.0, 7.5, 0.0),
    ),
    (
        "tokenrouter",
        "mistralai/mistral-small-2603",
        ModelPricing::new(0.15, 0.6, 0.015, 0.6, 0.0),
    ),
    (
        "tokenrouter",
        "mistralai/voxtral-small-24b-2507",
        ModelPricing::new(0.1, 0.3, 0.01, 0.3, 0.0),
    ),
    (
        "tokenrouter",
        "moonshotai/kimi-k2.5",
        ModelPricing::new(0.6, 3.0, 0.1, 3.0, 0.0),
    ),
    (
        "tokenrouter",
        "moonshotai/kimi-k2.6",
        ModelPricing::new(0.95, 4.0, 0.16, 4.0, 0.0),
    ),
    (
        "tokenrouter",
        "moonshotai/kimi-k2.7-code",
        ModelPricing::new(0.9286, 3.8571, 0.1857, 3.8571, 0.0),
    ),
    (
        "tokenrouter",
        "moonshotai/kimi-k3",
        ModelPricing::new(3.0, 15.0, 0.3, 15.0, 0.0),
    ),
    (
        "tokenrouter",
        "muse-ember-1.0",
        ModelPricing::new(0.1, 0.5, 0.004, 0.5, 0.0),
    ),
    (
        "tokenrouter",
        "muse-spark-1.1",
        ModelPricing::new(1.25, 4.25, 0.15, 4.25, 0.0),
    ),
    (
        "tokenrouter",
        "muse-spark-1.2",
        ModelPricing::new(1.25, 4.25, 0.15, 4.25, 0.0),
    ),
    (
        "tokenrouter",
        "muse-spark-1.2-contributor",
        ModelPricing::new(0.1, 0.2, 0.002, 0.2, 0.0),
    ),
    (
        "tokenrouter",
        "muse-spark-1.3",
        ModelPricing::new(1.25, 4.25, 0.15, 4.25, 0.0),
    ),
    (
        "tokenrouter",
        "muse-spark-1.3-contributor",
        ModelPricing::new(0.1, 0.2, 0.002, 0.2, 0.0),
    ),
    (
        "tokenrouter",
        "muse-wonder-1.0",
        ModelPricing::new(4.0, 20.0, 0.2, 20.0, 0.0),
    ),
    (
        "tokenrouter",
        "nvidia/nemotron-3-super-120b-a12b",
        ModelPricing::new(0.3, 0.9, 0.1, 0.9, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-4o-mini",
        ModelPricing::new(0.15, 0.6, 0.075, 0.6, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5",
        ModelPricing::new(1.25, 10.0, 0.125, 10.0, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5-image",
        ModelPricing::new(10.0, 40.0, 2.5, 40.0, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5-image-mini",
        ModelPricing::new(2.5, 8.0, 0.25, 8.0, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5-mini",
        ModelPricing::new(0.25, 2.0, 0.025, 2.0, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5.2",
        ModelPricing::new(1.75, 14.0, 0.175, 14.0, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5.3-codex",
        ModelPricing::new(1.75, 14.0, 0.175, 14.0, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5.4",
        ModelPricing::new(2.5, 15.0, 0.25, 15.0, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5.4-image-2",
        ModelPricing::new(8.0, 30.0, 2.0, 30.0, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5.4-mini",
        ModelPricing::new(0.75, 4.5, 0.075, 4.5, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5.4-nano",
        ModelPricing::new(0.2, 1.25, 0.02, 1.25, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5.4-pro",
        ModelPricing::new(30.0, 180.0, 0.0, 180.0, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5.5",
        ModelPricing::new(5.0, 30.0, 0.5, 30.0, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5.5-pro",
        ModelPricing::new(30.0, 180.0, 0.0, 180.0, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-5.6-luna",
        ModelPricing::new(0.2, 1.2, 0.02, 1.2, 0.25),
    ),
    (
        "tokenrouter",
        "openai/gpt-5.6-sol",
        ModelPricing::new(5.0, 30.0, 0.5, 30.0, 6.25),
    ),
    (
        "tokenrouter",
        "openai/gpt-5.6-terra",
        ModelPricing::new(2.0, 12.0, 0.2, 12.0, 2.5),
    ),
    (
        "tokenrouter",
        "openai/gpt-audio",
        ModelPricing::new(2.5, 10.0, 0.0, 10.0, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-audio-mini",
        ModelPricing::new(0.6, 2.4, 0.0, 2.4, 0.0),
    ),
    (
        "tokenrouter",
        "openai/gpt-oss-120b",
        ModelPricing::new(0.039, 0.18, 0.0, 0.18, 0.0),
    ),
    (
        "tokenrouter",
        "qwen/qwen3-coder-next",
        ModelPricing::new(0.12, 0.75, 0.06, 0.75, 0.0),
    ),
    (
        "tokenrouter",
        "qwen/qwen3.5-122b-a10b",
        ModelPricing::new(0.26, 2.08, 0.0, 2.08, 0.0),
    ),
    (
        "tokenrouter",
        "qwen/qwen3.5-35b-a3b",
        ModelPricing::new(0.1625, 1.3, 0.0, 1.3, 0.0),
    ),
    (
        "tokenrouter",
        "qwen/qwen3.5-397b-a17b",
        ModelPricing::new(0.39, 2.34, 0.0, 2.34, 0.0),
    ),
    (
        "tokenrouter",
        "qwen/qwen3.5-9b",
        ModelPricing::new(0.1, 0.15, 0.0, 0.15, 0.0),
    ),
    (
        "tokenrouter",
        "qwen/qwen3.5-flash",
        ModelPricing::new(0.1048, 0.4194, 0.0, 0.4194, 0.0),
    ),
    (
        "tokenrouter",
        "qwen/qwen3.5-plus-02-15",
        ModelPricing::new(0.26, 1.56, 0.0, 1.56, 0.0),
    ),
    (
        "tokenrouter",
        "qwen/qwen3.6-plus",
        ModelPricing::new(0.54, 3.21, 0.0, 3.21, 0.0),
    ),
    (
        "tokenrouter",
        "qwen/qwen3.7-max",
        ModelPricing::new(1.25, 3.75, 0.25, 3.75, 0.0),
    ),
    (
        "tokenrouter",
        "qwen/qwen3.7-plus",
        ModelPricing::new(0.4, 1.6, 0.08, 1.6, 0.0),
    ),
    (
        "tokenrouter",
        "qwen/qwen3.8-max",
        ModelPricing::new(2.0, 6.0, 0.25, 6.0, 2.5),
    ),
    (
        "tokenrouter",
        "qwen3.5-omni-plus",
        ModelPricing::new(1.0, 5.7143, 0.0, 5.7143, 0.0),
    ),
    (
        "tokenrouter",
        "qwen3.6-flash",
        ModelPricing::new(0.171, 1.029, 0.017, 1.029, 0.214),
    ),
    (
        "tokenrouter",
        "sakana/fugu-ultra",
        ModelPricing::new(5.0, 30.0, 0.5, 30.0, 0.0),
    ),
    (
        "tokenrouter",
        "seed-2-0-code-preview-260328",
        ModelPricing::new(1.0, 6.0, 0.2, 6.0, 0.008333),
    ),
    (
        "tokenrouter",
        "seed-2-0-lite-260428",
        ModelPricing::new(0.5, 4.0, 0.1, 4.0, 0.008333),
    ),
    (
        "tokenrouter",
        "seed-2-0-mini-260428",
        ModelPricing::new(0.2, 0.8, 0.04, 0.8, 0.00833),
    ),
    (
        "tokenrouter",
        "seed-2-0-pro-260328",
        ModelPricing::new(1.0, 6.0, 0.2, 6.0, 0.008333),
    ),
    (
        "tokenrouter",
        "stepfun/step-3.5-flash",
        ModelPricing::new(0.1, 0.3, 0.02, 0.3, 0.0),
    ),
    (
        "tokenrouter",
        "stepfun/step-3.7-flash",
        ModelPricing::new(0.2, 1.15, 0.04, 1.15, 0.0),
    ),
    (
        "tokenrouter",
        "tencent/hy3-preview",
        ModelPricing::new(0.066, 0.26, 0.029, 0.26, 0.0),
    ),
    (
        "tokenrouter",
        "x-ai/grok-4.1-fast",
        ModelPricing::new(0.2, 0.5, 0.05, 0.5, 0.0),
    ),
    (
        "tokenrouter",
        "x-ai/grok-4.20-beta",
        ModelPricing::new(2.0, 6.0, 0.2, 6.0, 0.0),
    ),
    (
        "tokenrouter",
        "x-ai/grok-4.3",
        ModelPricing::new(1.25, 2.5, 0.2, 2.5, 0.0),
    ),
    (
        "tokenrouter",
        "x-ai/grok-4.5",
        ModelPricing::new(2.0, 6.0, 0.5, 6.0, 0.0),
    ),
    (
        "tokenrouter",
        "x-ai/grok-build-0.1",
        ModelPricing::new(1.0, 2.0, 0.2, 2.0, 0.0),
    ),
    (
        "tokenrouter",
        "xiaomi/mimo-v2-flash",
        ModelPricing::new(0.1, 0.3, 0.01, 0.3, 0.0),
    ),
    (
        "tokenrouter",
        "xiaomi/mimo-v2-omni",
        ModelPricing::new(0.4, 2.0, 0.08, 2.0, 0.0),
    ),
    (
        "tokenrouter",
        "xiaomi/mimo-v2-pro",
        ModelPricing::new(1.0, 3.0, 0.2, 3.0, 0.0),
    ),
    (
        "tokenrouter",
        "xiaomi/mimo-v2.5",
        ModelPricing::new(0.4, 2.0, 0.08, 2.0, 0.0),
    ),
    (
        "tokenrouter",
        "xiaomi/mimo-v2.5-pro",
        ModelPricing::new(1.0, 3.0, 0.2, 3.0, 0.0),
    ),
    (
        "tokenrouter",
        "z-ai/glm-4.5-air",
        ModelPricing::new(0.13, 0.85, 0.025, 0.85, 0.0),
    ),
    (
        "tokenrouter",
        "z-ai/glm-4.6",
        ModelPricing::new(0.6, 2.2, 0.11, 2.2, 0.0),
    ),
    (
        "tokenrouter",
        "z-ai/glm-4.6v",
        ModelPricing::new(0.3, 0.9, 0.0, 0.9, 0.0),
    ),
    (
        "tokenrouter",
        "z-ai/glm-4.7",
        ModelPricing::new(0.6, 2.2, 0.11, 2.2, 0.0),
    ),
    (
        "tokenrouter",
        "z-ai/glm-5",
        ModelPricing::new(1.0, 3.2, 0.2, 3.2, 0.0),
    ),
    (
        "tokenrouter",
        "z-ai/glm-5-turbo",
        ModelPricing::new(1.2, 4.0, 0.24, 4.0, 0.0),
    ),
    (
        "tokenrouter",
        "z-ai/glm-5.1",
        ModelPricing::new(1.05, 3.5, 0.525, 3.5, 0.0),
    ),
    (
        "tokenrouter",
        "z-ai/glm-5.2",
        ModelPricing::new(1.4, 4.4, 0.26, 4.4, 0.0),
    ),
    (
        "tokenrouter",
        "z-ai/glm-5.3-free",
        ModelPricing::new(0.0, 0.0, 0.0, 0.0, 0.0),
    ),
];

/// Ordered pattern rows (54); first match wins.
pub(super) static PATTERN_PRICING: &[(&str, ModelPricing)] = &[
    (
        "*-codex-xhigh",
        ModelPricing::new(10.0, 40.0, 5.0, 60.0, 10.0),
    ),
    ("*-codex-high", ModelPricing::new(8.0, 32.0, 4.0, 48.0, 8.0)),
    ("*-codex-max", ModelPricing::new(8.0, 32.0, 4.0, 48.0, 8.0)),
    (
        "*-codex-mini-*",
        ModelPricing::new(1.5, 6.0, 0.75, 9.0, 1.5),
    ),
    ("*-codex-mini", ModelPricing::new(1.5, 6.0, 0.75, 9.0, 1.5)),
    (
        "*-codex-low",
        ModelPricing::new(1.75, 14.0, 0.175, 14.0, 1.75),
    ),
    (
        "*-codex-none",
        ModelPricing::new(1.75, 14.0, 0.175, 14.0, 1.75),
    ),
    (
        "*-codex-spark",
        ModelPricing::new(3.0, 12.0, 0.3, 12.0, 3.0),
    ),
    ("codex-*", ModelPricing::new(1.75, 14.0, 0.175, 14.0, 1.75)),
    ("*-codex", ModelPricing::new(1.75, 14.0, 0.175, 14.0, 1.75)),
    (
        "claude-opus-*",
        ModelPricing::new(5.0, 25.0, 0.5, 25.0, 6.25),
    ),
    (
        "claude-sonnet-*",
        ModelPricing::new(3.0, 15.0, 0.3, 15.0, 3.75),
    ),
    (
        "claude-haiku-*",
        ModelPricing::new(1.0, 5.0, 0.1, 5.0, 1.25),
    ),
    ("claude-*", ModelPricing::new(3.0, 15.0, 0.3, 15.0, 3.75)),
    (
        "gemini-*-flash-lite",
        ModelPricing::new(0.15, 1.25, 0.015, 1.875, 0.15),
    ),
    (
        "gemini-*-flash",
        ModelPricing::new(0.3, 2.5, 0.03, 3.75, 0.3),
    ),
    (
        "gemini-*-pro",
        ModelPricing::new(2.0, 12.0, 0.25, 18.0, 2.0),
    ),
    (
        "gemini-*helium*",
        ModelPricing::new(1.5, 7.5, 0.075, 7.5, 0.140625),
    ),
    (
        "gemini-4-*",
        ModelPricing::new(2.0, 10.0, 0.1, 10.0, 0.1875),
    ),
    ("gemini-3-*", ModelPricing::new(0.5, 3.0, 0.03, 4.5, 0.5)),
    ("gemini-2.5-*", ModelPricing::new(0.3, 2.5, 0.03, 3.75, 0.3)),
    ("gemini-*", ModelPricing::new(0.5, 3.0, 0.03, 4.5, 0.5)),
    ("gpt-5.6-*", ModelPricing::new(2.5, 15.0, 0.25, 15.0, 2.5)),
    (
        "gpt-5.3-*",
        ModelPricing::new(1.75, 14.0, 0.175, 14.0, 1.75),
    ),
    (
        "gpt-5.2-*",
        ModelPricing::new(1.75, 14.0, 0.175, 14.0, 1.75),
    ),
    (
        "gpt-5.1-*",
        ModelPricing::new(1.25, 10.0, 0.625, 10.0, 1.25),
    ),
    ("gpt-5-*", ModelPricing::new(1.25, 10.0, 0.625, 10.0, 1.25)),
    ("gpt-5*", ModelPricing::new(1.25, 10.0, 0.625, 10.0, 1.25)),
    ("gpt-4o-*", ModelPricing::new(0.15, 0.6, 0.075, 0.9, 0.15)),
    ("gpt-4o", ModelPricing::new(2.5, 10.0, 1.25, 15.0, 2.5)),
    ("gpt-4*", ModelPricing::new(2.5, 10.0, 1.25, 15.0, 2.5)),
    ("o1-*", ModelPricing::new(3.0, 12.0, 1.5, 18.0, 3.0)),
    ("o1", ModelPricing::new(15.0, 60.0, 7.5, 90.0, 15.0)),
    ("o3-*", ModelPricing::new(10.0, 40.0, 5.0, 60.0, 10.0)),
    ("o4-*", ModelPricing::new(2.0, 8.0, 1.0, 12.0, 2.0)),
    ("qwen3-coder-*", ModelPricing::new(1.0, 4.0, 0.5, 6.0, 1.0)),
    ("qwen*-coder-*", ModelPricing::new(1.0, 4.0, 0.5, 6.0, 1.0)),
    ("qwen*", ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5)),
    (
        "kimi-*-thinking",
        ModelPricing::new(1.8, 7.2, 0.9, 10.8, 1.8),
    ),
    (
        "kimi-k3.1-pro",
        ModelPricing::new(2.0, 10.0, 0.2, 10.0, 2.0),
    ),
    ("kimi-k3*", ModelPricing::new(3.0, 15.0, 0.3, 15.0, 3.0)),
    ("kimi-k2*", ModelPricing::new(1.2, 4.8, 0.6, 7.2, 1.2)),
    ("kimi-*", ModelPricing::new(1.0, 4.0, 0.5, 6.0, 1.0)),
    (
        "deepseek-*reasoner*",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.14),
    ),
    (
        "deepseek-r*",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.14),
    ),
    (
        "deepseek-v*",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.14),
    ),
    (
        "deepseek-*",
        ModelPricing::new(0.14, 0.28, 0.0028, 0.28, 0.14),
    ),
    ("glm-5*", ModelPricing::new(1.0, 4.0, 0.5, 6.0, 1.0)),
    ("glm-4*", ModelPricing::new(0.75, 3.0, 0.375, 4.5, 0.75)),
    ("glm-*", ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5)),
    ("MiniMax-*", ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5)),
    ("minimax-*", ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5)),
    ("grok-code-*", ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5)),
    ("grok-*", ModelPricing::new(0.5, 2.0, 0.25, 3.0, 0.5)),
];
