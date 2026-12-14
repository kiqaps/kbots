use std::path::PathBuf;

use clap::{Parser, Subcommand};
use kbots_server::ServerConfig;

#[derive(Debug, Parser)]
#[command(name = "kbots", version, about = "Self-hosted multi-bot AI workspace")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the kbots HTTP/SSE/WS server
    Serve {
        #[arg(long, default_value = "127.0.0.1", env = "KBOTS_HOST")]
        host: String,
        #[arg(long, default_value_t = 3000, env = "KBOTS_PORT")]
        port: u16,
        #[arg(long, default_value = ".kbots/kbots.db", env = "KBOTS_DB_PATH")]
        db_path: PathBuf,
        #[arg(long, default_value_t = false)]
        dev_no_auth: bool,
        #[arg(long, default_value_t = false)]
        emulator_mode: bool,
        #[arg(long, env = "KBOTS_WEB_DIR")]
        web_dir: Option<PathBuf>,
    },
    /// Run the local stateful emulator cluster (ACP, Cua, Slack, GitHub)
    Emulators {
        #[arg(long, default_value_t = 19000)]
        port_base: u16,
    },
    /// Export the OpenAPI 3.1 JSON schema to stdout
    Openapi,
    /// Database maintenance commands
    Db {
        #[command(subcommand)]
        action: DbAction,
    },
}

#[derive(Debug, Subcommand)]
enum DbAction {
    /// Run pending SQLite migrations
    Migrate {
        #[arg(long, default_value = ".kbots/kbots.db", env = "KBOTS_DB_PATH")]
        db_path: PathBuf,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    if !matches!(cli.command, Commands::Openapi) {
        tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "info,kbots=debug".into()),
            )
            .init();
    }

    match cli.command {
        Commands::Serve {
            host,
            port,
            db_path,
            dev_no_auth,
            emulator_mode,
            web_dir,
        } => {
            let web_dir = web_dir.or_else(|| {
                let candidate = PathBuf::from("web/dist");
                if candidate.is_dir() {
                    Some(candidate)
                } else {
                    None
                }
            });
            kbots_server::serve(ServerConfig {
                host,
                port,
                db_path,
                dev_no_auth,
                emulator_mode,
                web_dir,
            })
            .await?;
        }
        Commands::Emulators { port_base } => {
            let cluster = kbots_emulators::EmulatorCluster::spawn_with_port_base(port_base).await?;
            let summary = serde_json::to_string_pretty(&cluster.info())?;
            println!("{summary}");
            tracing::info!(
                port_base,
                "kbots emulator cluster running (press Ctrl-C to stop)"
            );
            let _ = tokio::signal::ctrl_c().await;
            cluster.shutdown();
        }
        Commands::Openapi => {
            println!("{}", kbots_server::openapi_json());
        }
        Commands::Db { action } => match action {
            DbAction::Migrate { db_path } => {
                let _pool =
                    kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(&db_path)).await?;
                tracing::info!(path = %db_path.display(), "migrations complete");
            }
        },
    }

    Ok(())
}
