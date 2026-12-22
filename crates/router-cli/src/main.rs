//! `9router-rs` binary: serve the router, or check the install.

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use router_core::Config;

#[derive(Parser)]
#[command(name = "9router-rs", version, about = "9Router, rewritten in Rust")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the HTTP router in the foreground.
    Serve {
        /// Port to bind.
        #[arg(long, env = "ROUTER_PORT")]
        port: Option<u16>,
    },
    /// Start the HTTP router (`--bg` for background daemon).
    Start {
        /// Port to bind.
        #[arg(long, env = "ROUTER_PORT")]
        port: Option<u16>,
        /// Detach into the background (pid + log in the data dir).
        #[arg(long)]
        bg: bool,
    },
    /// Stop the background router started with `start --bg`.
    Stop,
    /// Show whether the background router is running.
    Status,
    /// Print resolved configuration and provider lanes, then exit.
    Doctor,
}

fn pid_file(config: &Config) -> PathBuf {
    config.data_dir.join("9router-rs.pid")
}

fn log_file(config: &Config) -> PathBuf {
    config.data_dir.join("9router-rs.log")
}

fn read_pid(config: &Config) -> Option<u32> {
    std::fs::read_to_string(pid_file(config))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn start_bg(config: &Config) -> anyhow::Result<()> {
    if let Some(pid) = read_pid(config)
        && pid_alive(pid)
    {
        println!("9router-rs already running (pid {pid})");
        return Ok(());
    }
    std::fs::create_dir_all(&config.data_dir)?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_file(config))?;
    let exe = std::env::current_exe()?;
    // Own session via setsid(1) when available so the daemon survives
    // the terminal closing; plain detached spawn otherwise.
    let mut cmd = if std::process::Command::new("setsid")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        let mut c = std::process::Command::new("setsid");
        c.arg(&exe);
        c
    } else {
        std::process::Command::new(&exe)
    };
    cmd.arg("serve")
        .arg("--port")
        .arg(config.bind.port().to_string())
        .env("ROUTER_HOST", config.bind.ip().to_string())
        .env("ROUTER_DATA_DIR", &config.data_dir)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    let child = cmd.spawn()?;
    std::fs::write(pid_file(config), child.id().to_string())?;
    println!(
        "9router-rs started in background (pid {}, http://{}, log {})",
        child.id(),
        config.bind,
        log_file(config).display()
    );
    Ok(())
}

fn stop(config: &Config) -> anyhow::Result<()> {
    let Some(pid) = read_pid(config) else {
        println!("9router-rs is not running (no pid file)");
        return Ok(());
    };
    if pid_alive(pid) {
        let status = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()?;
        anyhow::ensure!(status.success(), "failed to signal pid {pid}");
        println!("9router-rs stopped (pid {pid})");
    } else {
        println!("9router-rs is not running (stale pid {pid})");
    }
    let _ = std::fs::remove_file(pid_file(config));
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    match Cli::parse().command {
        Command::Serve { port } => {
            let mut config = Config::from_env()?;
            if let Some(port) = port {
                config.bind.set_port(port);
            }
            router_server::serve(config).await?;
        }
        Command::Start { port, bg } => {
            let mut config = Config::from_env()?;
            if let Some(port) = port {
                config.bind.set_port(port);
            }
            if bg {
                start_bg(&config)?;
            } else {
                router_server::serve(config).await?;
            }
        }
        Command::Stop => stop(&Config::from_env()?)?,
        Command::Status => {
            let config = Config::from_env()?;
            match read_pid(&config) {
                Some(pid) if pid_alive(pid) => {
                    println!("9router-rs running (pid {pid}, http://{})", config.bind);
                }
                _ => println!("9router-rs not running"),
            }
        }
        Command::Doctor => {
            let config = Config::from_env()?;
            println!("9router-rs {}", env!("CARGO_PKG_VERSION"));
            println!("bind:     {}", config.bind);
            println!("data dir: {}", config.data_dir.display());
            for provider in router_providers::descriptors() {
                println!(
                    "provider: {} ({}) -> {}",
                    provider.id.as_str(),
                    provider.name,
                    provider.base_url
                );
            }
            // Building the client validates the Bun fingerprint config
            // against BoringSSL without touching the network.
            router_providers::fingerprint::bun_client()?;
            println!("fingerprint client: ok (Bun ClientHello, JA4 t13d1713h1)");
        }
    }
    Ok(())
}
