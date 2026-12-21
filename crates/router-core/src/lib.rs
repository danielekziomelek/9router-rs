//! Core types shared by every 9router-rs crate: configuration and errors.
//!
//! Provider, translation and storage behavior lives in its own crate and
//! is ported unit by unit under rust-anything (see `docs/PORTING.md`).

use std::net::SocketAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Runtime configuration, resolved from the environment with defaults
/// that need no setup: `9router-rs serve` works with zero configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// Address the HTTP server binds. Env: `ROUTER_HOST`, `ROUTER_PORT`.
    pub bind: SocketAddr,
    /// Directory for the SQLite database and runtime state.
    /// Env: `ROUTER_DATA_DIR`.
    pub data_dir: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 20128)),
            data_dir: PathBuf::from("data"),
        }
    }
}

impl Config {
    /// Read configuration from the environment, falling back to defaults.
    ///
    /// # Errors
    /// Returns [`Error::Config`] when an env value is present but invalid.
    pub fn from_env() -> Result<Self, Error> {
        let mut config = Self::default();
        if let Ok(host) = std::env::var("ROUTER_HOST") {
            let ip = host
                .parse()
                .map_err(|_| Error::Config(format!("ROUTER_HOST is not an IP address: {host}")))?;
            config.bind.set_ip(ip);
        }
        if let Ok(port) = std::env::var("ROUTER_PORT") {
            let port = port
                .parse()
                .map_err(|_| Error::Config(format!("ROUTER_PORT is not a port: {port}")))?;
            config.bind.set_port(port);
        }
        if let Ok(dir) = std::env::var("ROUTER_DATA_DIR") {
            config.data_dir = PathBuf::from(dir);
        }
        Ok(config)
    }
}

/// Errors shared across crates. Each crate wraps this with its own context
/// where a caller needs to tell failures apart.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid configuration: {0}")]
    Config(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_need_no_setup() {
        let config = Config::default();
        assert_eq!(config.bind.port(), 20128);
        assert!(config.bind.ip().is_loopback());
    }
}
