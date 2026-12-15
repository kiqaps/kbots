use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};
use kbots_cli::logs::{self, LogsViewOptions};
use kbots_cli::updater::{self, CheckResult, UpdateConfig, UpdateOutcome};
use kbots_core::logging::{DEFAULT_LOG_MAX_BYTES, DEFAULT_LOG_MAX_FILES};
use kbots_core::{
    DEFAULT_LOG_FILTER, LogConfig, LogFormat, LogHub, LoggingGuard, build_filter_for_level,
    init_logging,
};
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

    /// Coarse log level override (trace, debug, info, warn, error)
    #[arg(long, global = true, env = "KBOTS_LOG_LEVEL")]
    log_level: Option<String>,

    /// Full tracing EnvFilter directive (overrides --log-level and RUST_LOG)
    #[arg(long, global = true, env = "KBOTS_LOG")]
    log_filter: Option<String>,

    /// Console log format: compact, pretty, or json
    #[arg(
        long,
        global = true,
        default_value = "compact",
        env = "KBOTS_LOG_FORMAT"
    )]
    log_format: LogFormat,

    /// Directory for rotating JSONL log files (defaults to <data_dir>/logs for `serve`)
    #[arg(long, global = true, env = "KBOTS_LOG_DIR")]
    log_dir: Option<PathBuf>,

    /// Disable persistent rotating JSONL log file output
    #[arg(
        long,
        global = true,
        env = "KBOTS_NO_LOG_FILE",
        value_parser = clap::builder::BoolishValueParser::new(),
    )]
    no_log_file: bool,

    /// Maximum size in bytes of the active JSONL log file before rotation
    #[arg(
        long,
        global = true,
        default_value_t = DEFAULT_LOG_MAX_BYTES,
        env = "KBOTS_LOG_MAX_BYTES"
    )]
    log_max_bytes: u64,

    /// Maximum number of rotated JSONL log archive files to keep
    #[arg(
        long,
        global = true,
        default_value_t = DEFAULT_LOG_MAX_FILES,
        env = "KBOTS_LOG_MAX_FILES"
    )]
    log_max_files: usize,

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
        #[arg(
            long,
            env = "KBOTS_EMULATOR_MODE",
            value_parser = clap::builder::BoolishValueParser::new(),
        )]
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
    /// Inspect, filter, or live-tail persisted structured JSONL logs
    Logs {
        /// Database path used to infer default <data_dir>/logs if --log-dir is omitted
        #[arg(long, default_value = ".kbots/kbots.db", env = "KBOTS_DB_PATH")]
        db_path: PathBuf,
        /// Number of recent matching log entries to display
        #[arg(short = 'n', long, default_value_t = 100)]
        lines: usize,
        /// Minimum severity level filter (trace, debug, info, warn, error)
        #[arg(long)]
        level: Option<String>,
        /// Filter by tracing target substring (e.g. kbots_harness, kbots_sandbox)
        #[arg(long)]
        target: Option<String>,
        /// Case-insensitive text search across message, fields, and spans
        #[arg(long)]
        search: Option<String>,
        /// Filter by HTTP correlation request_id
        #[arg(long)]
        request_id: Option<String>,
        /// Filter by bot_id
        #[arg(long)]
        bot_id: Option<String>,
        /// Filter by thread_id
        #[arg(long)]
        thread_id: Option<String>,
        /// Emit raw JSONL entries instead of human-readable lines
        #[arg(long, default_value_t = false)]
        json: bool,
        /// Continuously follow newly written log entries (Ctrl-C to stop)
        #[arg(short = 'f', long, default_value_t = false)]
        follow: bool,
    },
    /// Run the local stateful emulator cluster (Cua, Slack, GitHub)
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

fn default_log_dir_for_db_path(db_path: &Path) -> PathBuf {
    db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join("logs"))
        .unwrap_or_else(|| PathBuf::from(".kbots/logs"))
}

fn resolve_log_filter(cli: &Cli) -> anyhow::Result<String> {
    if let Some(filter) = &cli.log_filter {
        let trimmed = filter.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    if let Ok(rust_log) = std::env::var("RUST_LOG") {
        let trimmed = rust_log.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    if let Some(level) = &cli.log_level {
        return Ok(build_filter_for_level(level)?);
    }
    Ok(DEFAULT_LOG_FILTER.to_string())
}

fn resolve_log_dir(cli: &Cli) -> Option<PathBuf> {
    if cli.no_log_file {
        return None;
    }
    if let Some(dir) = &cli.log_dir {
        return Some(dir.clone());
    }
    match &cli.command {
        Commands::Serve { db_path, .. } => Some(default_log_dir_for_db_path(db_path)),
        _ => None,
    }
}

fn should_init_logging(cli: &Cli) -> bool {
    !matches!(cli.command, Commands::Openapi | Commands::Logs { .. })
}

fn should_run_startup_auto_update(cli: &Cli) -> bool {
    !cli.no_auto_update
        && !updater::is_reexec_invocation()
        && !matches!(
            cli.command,
            Commands::Openapi | Commands::Update { .. } | Commands::Logs { .. }
        )
}

fn maybe_auto_update_and_reexec(log_guard: Option<&LoggingGuard>) -> anyhow::Result<()> {
    let exe_path = match updater::resolve_current_exe_path() {
        Ok(path) => path,
        Err(err) => {
            tracing::warn!(
                target: "kbots_cli::updater",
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
                target: "kbots_cli::updater",
                from = %from_version,
                to = %to_version,
                tag = %tag_name,
                path = %installed_path.display(),
                "updated kbots executable; re-executing"
            );
            if let Some(guard) = log_guard {
                guard.flush();
            }
            let original_args: Vec<OsString> = std::env::args_os().skip(1).collect();
            updater::reexec_updated_binary(&installed_path, &original_args)?;
        }
        Ok(UpdateOutcome::UpToDate {
            current_version,
            latest_version,
        }) => {
            tracing::debug!(
                target: "kbots_cli::updater",
                current = %current_version,
                latest = ?latest_version,
                "kbots is up to date"
            );
        }
        Err(err) => {
            tracing::warn!(
                target: "kbots_cli::updater",
                error = %err,
                "auto-update check failed; continuing with current binary"
            );
        }
    }

    Ok(())
}

async fn run_command(
    command: Commands,
    cli_log_dir: Option<PathBuf>,
    log_hub: Option<LogHub>,
) -> anyhow::Result<()> {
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
            tracing::info!(
                target: "kbots_cli::startup",
                version = env!("CARGO_PKG_VERSION"),
                pid = std::process::id(),
                host = %host,
                port,
                db_path = %db_path.display(),
                dev_no_auth,
                emulator_mode,
                sandbox_idle_timeout_secs,
                log_file = ?log_hub.as_ref().and_then(|h| h.log_file_path()),
                log_filter = ?log_hub.as_ref().map(|h| h.current_filter()),
                "starting kbots single-binary server"
            );
            kbots_server::serve(ServerConfig {
                host,
                port,
                db_path,
                dev_no_auth,
                emulator_mode,
                web_dir,
                sandbox_idle_timeout_secs,
                log_hub,
            })
            .await?;
        }
        Commands::Logs {
            db_path,
            lines,
            level,
            target,
            search,
            request_id,
            bot_id,
            thread_id,
            json,
            follow,
        } => {
            let log_dir = cli_log_dir.unwrap_or_else(|| default_log_dir_for_db_path(&db_path));
            logs::run_logs_command(LogsViewOptions {
                log_dir,
                lines,
                level,
                target,
                search,
                request_id,
                bot_id,
                thread_id,
                json,
                follow,
            })
            .await?;
        }
        Commands::Emulators { port_base } => {
            let cluster = kbots_emulators::EmulatorCluster::spawn_with_port_base(port_base).await?;
            let summary = serde_json::to_string_pretty(&cluster.info())?;
            println!("{summary}");
            tracing::info!(
                target: "kbots_cli::emulators",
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
                tracing::info!(
                    target: "kbots_cli::db",
                    path = %db_path.display(),
                    "migrations complete"
                );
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

    let (log_hub, _log_guard) = if should_init_logging(&cli) {
        let filter = resolve_log_filter(&cli)?;
        let log_dir = resolve_log_dir(&cli);
        let config = LogConfig {
            filter,
            format: cli.log_format,
            log_dir,
            max_file_size_bytes: cli.log_max_bytes,
            max_files: cli.log_max_files,
            ..LogConfig::default()
        };
        let (hub, guard) = init_logging(config)?;
        (Some(hub), Some(guard))
    } else {
        (None, None)
    };

    if should_run_startup_auto_update(&cli) {
        maybe_auto_update_and_reexec(_log_guard.as_ref())?;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = rt.block_on(run_command(cli.command, cli.log_dir, log_hub));
    if let Err(ref err) = result {
        tracing::error!(
            target: "kbots_cli::main",
            error = %err,
            "kbots exited with error"
        );
    }
    result
}
