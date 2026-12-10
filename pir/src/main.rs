//! `pir` — PiTether CLI: setup, relay control, device management.

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "pir", version, about = "PiTether CLI")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create the relay data dir, user account, and bridge identity
    Setup {
        /// Relay state directory
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Relay bind address written into the bridge config
        #[arg(long, default_value = "0.0.0.0:3075")]
        bind: String,
        /// Explicit room name. Omit to let the bridge derive one from the
        /// machine + working directory (two Pi instances in different
        /// project dirs then auto-separate rooms).
        #[arg(long)]
        room: Option<String>,
        /// Username (skips the prompt)
        #[arg(long)]
        username: Option<String>,
        /// Password (skips the prompt; avoid on shared terminals)
        #[arg(long)]
        password: Option<String>,
        /// Allow missing credentials to fail instead of prompting
        #[arg(long)]
        non_interactive: bool,
        /// Copy the bridge extension into ~/.pi/agent/extensions/pitether
        #[arg(long)]
        install_bridge: bool,
        /// Path to the bridge/ source directory
        #[arg(long)]
        bridge_source: Option<PathBuf>,
        /// Where to write the bridge config JSON
        #[arg(long)]
        bridge_config: Option<PathBuf>,
    },
    /// Relay commands
    Relay {
        #[command(subcommand)]
        command: RelayCommand,
    },
    /// Device token management (shares the relay's data dir)
    Devices {
        #[command(subcommand)]
        command: DevicesCommand,
    },
}

#[derive(Subcommand)]
enum RelayCommand {
    /// Run the WebSocket relay in the foreground
    Run {
        /// Bind address
        #[arg(long, default_value = "0.0.0.0:3075")]
        bind: SocketAddr,
        /// Relay state directory
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Default room for clients
        #[arg(long, default_value = "default")]
        room: String,
    },
}

#[derive(Subcommand)]
enum DevicesCommand {
    /// List enrolled devices
    List {
        /// Relay state directory
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Revoke a device token
    Revoke {
        /// Device id to revoke
        device_id: String,
        /// Relay state directory
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Setup {
            data_dir,
            bind,
            room,
            username,
            password,
            non_interactive,
            install_bridge,
            bridge_source,
            bridge_config,
        } => {
            let report = pir::run_setup(&pir::SetupOptions {
                data_dir,
                bind,
                room,
                non_interactive,
                username,
                password,
                install_bridge,
                bridge_source,
                bridge_config_path: bridge_config,
            })?;
            println!("PiTether setup complete.");
            println!("  data dir:        {}", report.data_dir.display());
            println!("  bridge config:   {}", report.bridge_config_path.display());
            println!("  bridge pubkey:   {}", report.bridge_pubkey);
            match &report.room {
                Some(room) => println!("  room:            {room}"),
                None => println!(
                    "  room:            (derived per working directory — pass --room to pin one)"
                ),
            }
            if let Some(target) = report.installed_bridge_to {
                println!("  bridge installed:{}", target.display());
            }
            println!(
                "\nStart the relay with:  pir relay run --data-dir {}",
                report.data_dir.display()
            );
            println!("Then start Pi with the pitether extension loaded.");
            Ok(())
        }
        Command::Relay {
            command:
                RelayCommand::Run {
                    bind,
                    data_dir,
                    room,
                },
        } => {
            tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                        "pitether_relay=debug,info".parse().expect("valid filter")
                    }),
                )
                .init();
            let relay = pitether_relay::Relay::new(pitether_relay::Config {
                bind,
                data_dir: data_dir.unwrap_or_else(pir::default_data_dir),
                default_room: room,
            })?;
            relay.serve().await?;
            Ok(())
        }
        Command::Devices {
            command: DevicesCommand::List { data_dir },
        } => {
            let devices = pir::list_devices(data_dir.as_deref())?;
            if devices.is_empty() {
                println!("no devices enrolled yet");
            }
            for d in devices {
                let status = if d.revoked { "REVOKED" } else { "active" };
                println!(
                    "{:<24} user={:<16} created={} {}",
                    d.device_id, d.user, d.created_at, status
                );
            }
            Ok(())
        }
        Command::Devices {
            command:
                DevicesCommand::Revoke {
                    device_id,
                    data_dir,
                },
        } => {
            if pir::revoke_device(&device_id, data_dir.as_deref())? {
                println!("revoked {device_id}");
                println!("note: a running relay picks this up on the device's next reconnect");
                Ok(())
            } else {
                anyhow::bail!("no device with id {device_id}");
            }
        }
    }
}
