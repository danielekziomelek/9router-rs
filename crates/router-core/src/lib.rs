//! Core types shared by every 9router-rs crate: configuration and errors.
//!
//! Provider and translation behavior lives in its own crate and is
//! ported unit by unit under rust-anything (see `docs/PORTING.md`).
//! Stored configuration (`<data_dir>/config.json`) is
//! [`config_store`], ported from bansos-router-go.

pub mod config_store;
pub mod pricing;
pub mod sha256;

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
        let (stored, invalid) =
            config_store::load_file(&config_store::config_file(&config.data_dir));
        config.config_invalid = invalid;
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

    /// Bind gate (Jayden 2026-12-23): while dashboard auth is
    /// off, refuse any non-loopback bind unconditionally. There
    /// is no escape hatch — the former
    /// `unsafeAllowNonLoopbackBind` setting is dropped with a
    /// warning (see `config_store::load_config_warnings`).
    /// Loopback includes `127.0.0.0/8` and `::1` (`is_loopback`);
    /// `0.0.0.0/::` are refused. Hostnames are rejected: only IP
    /// literals parse (`ROUTER_HOST` errors, stored bind warns
    /// and keeps the loopback default). Revisit when keys/auth land.
    ///
    /// # Errors
    /// Returns [`Error::Config`] naming the refused address.
    pub fn ensure_loopback_bind(&self) -> Result<(), Error> {
        if self.bind.ip().is_loopback() {
            Ok(())
        } else {
            Err(Error::Config(format!(
                "refusing non-loopback bind {}: dashboard auth is off, \
                 so 9router-rs only binds loopback (127.0.0.1/::1). \
                 Remove ROUTER_HOST / stored bind, or wait for keys/auth",
                self.bind
            )))
        }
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
    fn bind_gate_refuses_non_loopback() {
        let mut config = Config::default();
        assert!(config.ensure_loopback_bind().is_ok());
        config.bind.set_ip("::1".parse().unwrap());
        assert!(config.ensure_loopback_bind().is_ok());
        for ip in ["0.0.0.0", "::", "192.168.1.5", "10.0.0.2"] {
            config.bind.set_ip(ip.parse().unwrap());
            let err = config.ensure_loopback_bind().unwrap_err().to_string();
            assert!(err.contains("refusing non-loopback bind"), "{err}");
            assert!(err.contains(ip), "{err}");
        }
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
