//! `9router-rs` binary: serve the router, or check the install.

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
    /// Run the HTTP router.
    Serve {
        /// Port to bind.
        #[arg(long, env = "ROUTER_PORT")]
        port: Option<u16>,
    },
    /// Print resolved configuration and provider lanes, then exit.
    Doctor,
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
