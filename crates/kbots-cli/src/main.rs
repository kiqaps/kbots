use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use kbots_cli::updater::{self, CheckResult, UpdateConfig, UpdateOutcome};
use kbots_server::ServerConfig;

#[derive(Debug, Parser)]
#[command(name = "kbots", version, about = "Self-hosted multi-bot AI workspace")]
struct Cli {
    /// Skip the automatic GitHub Releases update check on startup
    #[arg(
        long,
        global = true,
        env = "KBOTS_NO_AUTO_UPDATE",
        value_parser = clap::builder::BoolishValueParser::new(),
    )]
    no_auto_update: bool,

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
        /// Idle timeout in seconds before automatically stopping unused Bot Computers (0 disables default auto-stop)
        #[arg(
            long,
            default_value_t = kbots_server::DEFAULT_SANDBOX_IDLE_TIMEOUT_SECS,
            env = "KBOTS_SANDBOX_IDLE_TIMEOUT_SECS"
        )]
        sandbox_idle_timeout_secs: u64,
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
    /// Check for and install the latest kbots release from GitHub
    Update {
        /// Only check if a newer release is available without installing it
        #[arg(long, default_value_t = false)]
        check: bool,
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

fn should_run_startup_auto_update(cli: &Cli) -> bool {
    !cli.no_auto_update
        && !updater::is_reexec_invocation()
        && !matches!(cli.command, Commands::Openapi | Commands::Update { .. })
}

fn maybe_auto_update_and_reexec() -> anyhow::Result<()> {
    let exe_path = match updater::resolve_current_exe_path() {
        Ok(path) => path,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "could not resolve current executable path; skipping auto-update"
            );
            return Ok(());
        }
    };

    let config = UpdateConfig::from_env();

    // Run the update check/download inside a scoped single-threaded runtime that is
    // fully dropped before `execve` so no background threads or sockets remain alive.
    let outcome = {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(updater::check_and_install_update(&config, &exe_path))
    };

    match outcome {
        Ok(UpdateOutcome::Updated {
            from_version,
            to_version,
            tag_name,
            installed_path,
        }) => {
            tracing::info!(
                from = %from_version,
                to = %to_version,
                tag = %tag_name,
                path = %installed_path.display(),
                "updated kbots executable; re-executing"
            );
            let original_args: Vec<OsString> = std::env::args_os().skip(1).collect();
            updater::reexec_updated_binary(&installed_path, &original_args)?;
        }
        Ok(UpdateOutcome::UpToDate {
            current_version,
            latest_version,
        }) => {
            tracing::debug!(
                current = %current_version,
                latest = ?latest_version,
                "kbots is up to date"
            );
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "auto-update check failed; continuing with current binary"
            );
        }
    }

    Ok(())
}

async fn run_command(command: Commands) -> anyhow::Result<()> {
    match command {
        Commands::Serve {
            host,
            port,
            db_path,
            dev_no_auth,
            emulator_mode,
            web_dir,
            sandbox_idle_timeout_secs,
        } => {
            kbots_server::serve(ServerConfig {
                host,
                port,
                db_path,
                dev_no_auth,
                emulator_mode,
                web_dir,
                sandbox_idle_timeout_secs,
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
        Commands::Update { check } => {
            let config = UpdateConfig::from_env();
            if check {
                match updater::check_for_update(&config).await? {
                    CheckResult::UpToDate {
                        current_version,
                        latest_version,
                    } => match latest_version {
                        Some(latest) => println!(
                            "kbots {current_version} is up to date (latest release: v{latest})."
                        ),
                        None => println!(
                            "kbots {current_version} is up to date (no published releases found)."
                        ),
                    },
                    CheckResult::UpdateAvailable(update) => {
                        println!(
                            "Update available: {} -> {} ({}, asset {})",
                            update.current_version,
                            update.latest_version,
                            update.tag_name,
                            update.asset_name
                        );
                    }
                }
            } else {
                let exe_path = updater::resolve_current_exe_path()?;
                match updater::check_and_install_update(&config, &exe_path).await? {
                    UpdateOutcome::UpToDate {
                        current_version,
                        latest_version,
                    } => match latest_version {
                        Some(latest) => println!(
                            "kbots {current_version} is already up to date (latest release: v{latest})."
                        ),
                        None => println!(
                            "kbots {current_version} is already up to date (no published releases found)."
                        ),
                    },
                    UpdateOutcome::Updated {
                        from_version,
                        to_version,
                        tag_name,
                        installed_path,
                    } => {
                        println!(
                            "Updated kbots from {from_version} to {to_version} ({tag_name}) at {}.",
                            installed_path.display()
                        );
                    }
                }
            }
        }
    }

    Ok(())
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    if !matches!(cli.command, Commands::Openapi) {
        tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "info,kbots=debug".into()),
            )
            .init();
    }

    if should_run_startup_auto_update(&cli) {
        maybe_auto_update_and_reexec()?;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(run_command(cli.command))
}
