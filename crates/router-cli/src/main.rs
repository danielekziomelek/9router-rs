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
    /// Dashboard auth maintenance (local file access only).
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
}

#[derive(Subcommand)]
enum AuthCommand {
    /// Clear the dashboard password, turn requireLogin off
    /// and revoke every session. Local only: there is no
    /// remote reset endpoint. Works while the server runs.
    ResetPassword {
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
}

fn pid_file(config: &Config) -> PathBuf {
    config.data_dir.join("9router-rs.pid")
}

fn log_file(config: &Config) -> PathBuf {
    config.data_dir.join("9router-rs.log")
}

/// Pid file holds `pid port` (older files: bare pid).
fn read_pid(config: &Config) -> Option<(u32, Option<u16>)> {
    let raw = std::fs::read_to_string(pid_file(config)).ok()?;
    let mut parts = raw.split_whitespace();
    let pid = parts.next()?.parse().ok()?;
    let port = parts.next().and_then(|p| p.parse().ok());
    Some((pid, port))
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
    // Fail fast on the bind matrix; the child `serve`
    // re-evaluates it from the stores (no stale verdict
    // rides the env handoff).
    router_server::auth::bind_verdict(&config.data_dir, config.bind.ip())
        .map_err(anyhow::Error::msg)?;
    if let Some((pid, _)) = read_pid(config)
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
        .env("ROUTER_DATA_DIR", &config.data_dir)
        .stdin(std::process::Stdio::null());
    // Only pin the host in the child when it is not the default,
    // so the dashboard bind flag reflects a real pin, not the
    // daemon handoff. A file-set bind is re-read by the child.
    if !config.bind.ip().is_loopback() || config.bind_flag {
        cmd.env("ROUTER_HOST", config.bind.ip().to_string());
    }
    cmd.stdout(log.try_clone()?).stderr(log);
    let mut child = cmd.spawn()?;
    let pid = child.id();
    std::fs::write(pid_file(config), format!("{pid} {}", config.bind.port()))?;
    // Verify the child actually came up: a stale server still holding
    // the port makes it die on bind instantly, and reporting success
    // then sends every probe to the old process.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait()? {
            let _ = std::fs::remove_file(pid_file(config));
            anyhow::bail!(
                "9router-rs exited immediately ({status}); is {} already in use? log: {}",
                config.bind,
                log_file(config).display()
            );
        }
        if std::net::TcpStream::connect_timeout(&config.bind, std::time::Duration::from_millis(200))
            .is_ok()
        {
            // Port answers; make sure it is our child answering, not
            // an older server it is about to lose the bind race to.
            std::thread::sleep(std::time::Duration::from_millis(300));
            if child.try_wait()?.is_none() {
                break;
            }
            continue;
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    println!(
        "9router-rs started in background (pid {pid}, http://{}, log {})",
        config.bind,
        log_file(config).display()
    );
    Ok(())
}

fn stop(config: &Config) -> anyhow::Result<()> {
    let Some((pid, _)) = read_pid(config) else {
        println!("9router-rs is not running (no pid file)");
        return Ok(());
    };
    if pid_alive(pid) {
        let status = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()?;
        anyhow::ensure!(status.success(), "failed to signal pid {pid}");
        // Report stopped only once it is actually gone; a wedged
        // process keeping the port is the failure this must surface.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while pid_alive(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        anyhow::ensure!(
            !pid_alive(pid),
            "pid {pid} still running after SIGTERM; kill it manually"
        );
        println!("9router-rs stopped (pid {pid})");
    } else {
        println!("9router-rs is not running (stale pid {pid})");
    }
    let _ = std::fs::remove_file(pid_file(config));
    Ok(())
}

/// Stored config summary for `doctor`: file state, warnings and
/// the normalized fields that take effect (never the Kilo key).
fn print_stored_config(config: &Config) {
    use router_core::config_store;
    let file = config_store::config_file(&config.data_dir);
    let present = file.exists();
    println!(
        "config:   {} ({})",
        file.display(),
        if config.config_invalid {
            "invalid, defaults in effect"
        } else if present {
            "loaded"
        } else {
            "absent, defaults"
        }
    );
    let (migrated, backups) = config_store::legacy_import_state(&config.data_dir);
    if migrated || backups > 0 {
        println!(
            "legacy:   bansos import {} backups {backups}",
            if migrated { "migrated" } else { "not migrated" }
        );
    }
    let content = std::fs::read(&file).ok();
    for warning in
        config_store::load_config_warnings(&file.display().to_string(), content.as_deref())
    {
        println!("warning:  {warning}");
    }
    let stored = &config.stored;
    println!(
        "stored:   port {} bind {} retry {}/{}s body {} security {}/{}",
        stored.port,
        stored.bind,
        stored.retry.max_retries,
        stored.retry.max_timeout_seconds,
        stored.max_body_bytes,
        stored.security.mode,
        stored.security.dlp
    );
    for combo in &stored.combos {
        println!(
            "combo:    {} -> {}",
            config_store::combo_id(&combo.name),
            combo.models.join(", ")
        );
    }
    let plugins = [
        ("rtk", &stored.plugins.rtk),
        ("caveman", &stored.plugins.caveman),
        ("ponytail", &stored.plugins.ponytail),
        ("adhd", &stored.plugins.adhd),
        ("antislop", &stored.plugins.antislop),
    ];
    let enabled: Vec<String> = plugins
        .iter()
        .filter(|(_, plugin)| plugin.enabled)
        .map(|(name, plugin)| format!("{name}/{}", plugin.level))
        .collect();
    println!(
        "plugins:  {}",
        if enabled.is_empty() {
            "all off".to_string()
        } else {
            enabled.join(", ")
        }
    );
    println!(
        "{}",
        router_core::config_store::vault_doctor_line(&stored.vault)
    );
    for error in &stored.vault.errors {
        println!("warning:  {error}");
    }
    println!(
        "kilo:     key {} models {}",
        if stored.kilo_api_key.is_empty() {
            "unset"
        } else {
            "set"
        },
        if stored.kilo_models.is_empty() {
            "-".to_string()
        } else {
            stored.kilo_models.join(", ")
        }
    );
}

/// `auth reset-password`: local file access only, confirm
/// unless `--yes`, works while the server runs.
fn reset_password(yes: bool) -> anyhow::Result<()> {
    let config = Config::from_env()?;
    if !yes {
        use std::io::Write as _;
        print!(
            "Clear the dashboard password in {}, turn requireLogin off and revoke all sessions? [y/N] ",
            config.data_dir.display()
        );
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("aborted");
            return Ok(());
        }
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let summary = router_server::auth::cli_reset_password(&config.data_dir, now_ms)
        .map_err(anyhow::Error::msg)?;
    println!("{summary}");
    Ok(())
}

fn main() -> anyhow::Result<()> {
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
                config.port_flag = true;
            }
            router_server::serve(&config)?;
        }
        Command::Start { port, bg } => {
            let mut config = Config::from_env()?;
            if let Some(port) = port {
                config.bind.set_port(port);
                config.port_flag = true;
            }
            if bg {
                start_bg(&config)?;
            } else {
                router_server::serve(&config)?;
            }
        }
        Command::Stop => stop(&Config::from_env()?)?,
        Command::Status => {
            let config = Config::from_env()?;
            match read_pid(&config) {
                Some((pid, port)) if pid_alive(pid) => {
                    let mut bind = config.bind;
                    if let Some(port) = port {
                        bind.set_port(port);
                    }
                    println!("9router-rs running (pid {pid}, http://{bind})");
                }
                _ => println!("9router-rs not running"),
            }
        }
        Command::Doctor => {
            let config = Config::from_env()?;
            println!("9router-rs {}", env!("CARGO_PKG_VERSION"));
            println!("bind:     {}", config.bind);
            println!(
                "{}",
                router_server::auth::bind_doctor_line(&config.data_dir, config.bind)
            );
            println!(
                "{}",
                router_server::auth::doctor_line(
                    &config.data_dir,
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX)),
                )
            );
            println!("data dir: {}", config.data_dir.display());
            println!("{}", router_server::activity::doctor_line(&config.data_dir));
            println!(
                "{}",
                router_server::catalog_sync::doctor_line(&config.data_dir)
            );
            println!("{}", router_server::keys::doctor_line(&config.data_dir));
            println!(
                "{}",
                router_server::guardrails::doctor_line(&config.data_dir)
            );
            print_stored_config(&config);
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
        Command::Auth {
            command: AuthCommand::ResetPassword { yes },
        } => reset_password(yes)?,
    }
    Ok(())
}
