//! Upstream providers.
//!
//! Scope is deliberately narrow first: OpenCode Zen (free) and Kilo Code
//! (free), the two lanes this fork exists for. Each provider's request
//! shaping, catalog and error behavior is ported from
//! [9router-go](https://github.com/luqman-v1/9router-go) unit by unit
//! under rust-anything; nothing here is hand-copied behavior without a
//! recorded parity check (see `docs/PORTING.md`).

pub mod fingerprint;
pub mod kilo;
pub mod zen_catalog;
pub mod zen_executor;
pub mod zen_identity;
pub mod zen_transform;

use serde::{Deserialize, Serialize};

/// A provider lane this build can route to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderId {
    /// OpenCode Zen free models.
    ZenFree,
    /// Kilo Code free models.
    KiloFree,
}

impl ProviderId {
    /// Every provider in this build, in routing-preference order.
    pub const ALL: [Self; 2] = [Self::ZenFree, Self::KiloFree];

    /// Stable identifier used in config, logs and the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ZenFree => "zen-free",
            Self::KiloFree => "kilo-free",
        }
    }

    /// Human-readable name for the dashboard and CLI.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::ZenFree => "OpenCode Zen (free)",
            Self::KiloFree => "Kilo Code (free)",
        }
    }
}

/// Static description of a provider lane: where it lives and what it is.
/// Live catalogs and request shaping arrive with each provider's port unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderDescriptor {
    pub id: ProviderId,
    pub name: &'static str,
    /// Base URL chat completions are posted under.
    pub base_url: &'static str,
    /// Whether the lane needs a user API key. Both free lanes do not.
    pub requires_api_key: bool,
}

/// Descriptors for every provider in this build.
#[must_use]
pub fn descriptors() -> Vec<ProviderDescriptor> {
    vec![
        ProviderDescriptor {
            id: ProviderId::ZenFree,
            name: ProviderId::ZenFree.display_name(),
            base_url: "https://opencode.ai/inference/openai/v1",
            requires_api_key: false,
        },
        ProviderDescriptor {
            id: ProviderId::KiloFree,
            name: ProviderId::KiloFree.display_name(),
            base_url: "https://ai-gateway.kilo.ai/api/v1",
            requires_api_key: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_lanes_need_no_key() {
        let all = descriptors();
        assert_eq!(all.len(), ProviderId::ALL.len());
        assert!(all.iter().all(|d| !d.requires_api_key));
    }
}
