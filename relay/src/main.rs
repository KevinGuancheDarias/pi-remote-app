//! Standalone relay binary (the `pir relay run` path links the lib).

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;

#[derive(Parser)]
#[command(name = "pitether-relay", version, about = "PiTether WebSocket relay")]
struct Args {
    /// Bind address (host:port)
    #[arg(long, default_value = "0.0.0.0:3075")]
    bind: SocketAddr,
    /// Data directory (users, devices, bridge allowlist, audit log)
    #[arg(long, default_value = "~/.local/share/pitether")]
    data_dir: PathBuf,
    /// Default room name for clients
    #[arg(long, default_value = "default")]
    room: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "pitether_relay=info,tower_http=warn".into()),
        )
        .init();

    let args = Args::parse();
    let relay = pitether_relay::Relay::new(pitether_relay::Config {
        bind: args.bind,
        data_dir: args.data_dir,
        default_room: args.room,
    })?;
    relay.serve().await
}
