//! Core types shared by every 9router-rs crate: configuration and errors.
//!
//! Provider and translation behavior lives in its own crate and is
//! ported unit by unit under rust-anything (see `docs/PORTING.md`).
//! Stored configuration (`<data_dir>/config.json`) is
//! [`config_store`], ported from bansos-router-go.

pub mod config_store;
pub mod pricing;
pub mod sha256;
pub mod vault;

use std::net::SocketAddr;
use std::path::PathBuf;

use serde::Serialize;

use config_store::StoredConfig;

/// Runtime configuration, resolved from the environment and the
/// stored config file with defaults that need no setup:
/// `9router-rs serve` works with zero configuration.
///
/// Precedence for the bind address: `ROUTER_HOST`/`ROUTER_PORT`
/// env (and the CLI `--port`, applied by the caller) win over the
/// config file; the file's `bind`/`port` apply only when the file
/// explicitly sets them, so a config file that only carries
/// combos/retry never moves the default `127.0.0.1:20128` bind,
/// and no config file changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Config {
    /// Address the HTTP server binds. Env: `ROUTER_HOST`, `ROUTER_PORT`.
    pub bind: SocketAddr,
    /// Directory for runtime state and `config.json`.
    /// Env: `ROUTER_DATA_DIR`; default `~/.9router-rs`.
    pub data_dir: PathBuf,
    /// Normalized stored config (`<data_dir>/config.json`, or
    /// defaults when absent/invalid).
    pub stored: StoredConfig,
    /// The config file existed but was not a valid config object;
    /// defaults are in effect.
    pub config_invalid: bool,
    /// Port pinned by CLI flag or `ROUTER_PORT` (dashboard
    /// `flags.port`; a restart would keep it).
    pub port_flag: bool,
    /// Bind pinned by `ROUTER_HOST` (dashboard `flags.bind`).
    pub bind_flag: bool,
    /// Credential vault (1b), env-only master key.
    #[serde(skip)]
    pub vault: vault::Vault,
}

/// Default state directory: `~/.9router-rs`, so `start --bg`,
/// `stop` and `status` agree on the pid file with no env setup
/// (a relative `./data` default made `stop` miss the pid file
/// whenever `start` ran with `ROUTER_DATA_DIR` set). Falls back
/// to `./data` only when `HOME` is unset or empty.
fn default_data_dir(home: Option<std::ffi::OsString>) -> PathBuf {
    match home {
        Some(home) if !home.is_empty() => PathBuf::from(home).join(".9router-rs"),
        _ => PathBuf::from("data"),
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 20128)),
            data_dir: default_data_dir(std::env::var_os("HOME")),
            stored: config_store::default_config(),
            config_invalid: false,
            port_flag: false,
            bind_flag: false,
            vault: vault::Vault::disabled(),
        }
    }
}

impl Config {
    /// Read configuration from the environment and the stored
    /// config file, falling back to defaults.
    ///
    /// # Errors
    /// Returns [`Error::Config`] when an env value is present but invalid.
    pub fn from_env() -> Result<Self, Error> {
        let mut config = Self::default();
        if let Ok(dir) = std::env::var("ROUTER_DATA_DIR") {
            config.data_dir = PathBuf::from(dir);
        }
        for line in config_store::import_legacy_bansos_config(
            &config.data_dir,
            std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .as_deref(),
        ) {
            eprintln!("9router-rs: {line}");
        }
        let (mut stored, invalid) =
            config_store::load_file(&config_store::config_file(&config.data_dir));
        config.config_invalid = invalid;
        // Vault (1b): open sealed slots, migrate plaintext
        // when ROUTER_MASTER_KEY is set. After legacy import
        // so bansos-imported plaintext seals on first boot;
        // the bansos backup leg is ledgered (backups are not
        // rewritten, retention-bounded 0600).
        config.vault = vault::Vault::from_env();
        for line in config_store::apply_vault(&config.data_dir, &mut stored, &config.vault) {
            eprintln!("9router-rs: {line}");
        }
        // File bind/port only when explicitly set and usable; an
        // unusable stored value keeps the default (doctor shows
        // the stored value next to the effective bind).
        if stored.file_sets("bind")
            && let Ok(ip) = stored.bind.parse()
        {
            config.bind.set_ip(ip);
        }
        if stored.file_sets("port")
            && let Ok(port) = u16::try_from(stored.port)
        {
            config.bind.set_port(port);
        }
        config.stored = stored;
        if let Ok(host) = std::env::var("ROUTER_HOST") {
            config.bind_flag = true;
            let ip = host
                .parse()
                .map_err(|_| Error::Config(format!("ROUTER_HOST is not an IP address: {host}")))?;
            config.bind.set_ip(ip);
        }
        if let Ok(port) = std::env::var("ROUTER_PORT") {
            config.port_flag = true;
            let port = port
                .parse()
                .map_err(|_| Error::Config(format!("ROUTER_PORT is not a port: {port}")))?;
            config.bind.set_port(port);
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
        assert_eq!(config.stored.combos.len(), 0);
        assert!(!config.config_invalid);
    }

    #[test]
    fn default_data_dir_is_home_dotdir() {
        assert_eq!(
            default_data_dir(Some("/home/x".into())),
            PathBuf::from("/home/x/.9router-rs")
        );
        assert_eq!(default_data_dir(None), PathBuf::from("data"));
        assert_eq!(default_data_dir(Some("".into())), PathBuf::from("data"));
    }
}
