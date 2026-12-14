pub mod models;
pub mod repos;

use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, Instant};

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Pool, Sqlite};

pub use models::*;

pub type DbPool = Pool<Sqlite>;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[derive(Debug, Clone)]
pub struct DbConfig {
    pub url: String,
    pub max_connections: u32,
}

impl DbConfig {
    pub fn from_path(path: impl AsRef<Path>) -> Self {
        Self {
            url: format!("sqlite://{}", path.as_ref().display()),
            max_connections: 8,
        }
    }

    pub fn in_memory() -> Self {
        Self {
            url: "sqlite::memory:".to_string(),
            max_connections: 1,
        }
    }
}

pub async fn connect_and_migrate(cfg: &DbConfig) -> Result<DbPool, sqlx::Error> {
    let started = Instant::now();
    if let Some(path_str) = cfg.url.strip_prefix("sqlite://")
        && path_str != ":memory:"
    {
        let p = Path::new(path_str);
        if let Some(parent) = p.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
    }

    let is_memory = cfg.url.contains(":memory:");
    let effective_max_conns = if is_memory {
        1
    } else {
        cfg.max_connections.max(1)
    };
    let mut opts = SqliteConnectOptions::from_str(&cfg.url)?
        .create_if_missing(true)
        .foreign_keys(true)
        .busy_timeout(Duration::from_millis(5000))
        .synchronous(SqliteSynchronous::Normal);

    if !is_memory {
        opts = opts.journal_mode(SqliteJournalMode::Wal);
    }

    tracing::debug!(
        target: "kbots_db",
        url = %cfg.url,
        in_memory = is_memory,
        wal = !is_memory,
        max_connections = effective_max_conns,
        "connecting to SQLite database"
    );

    let pool = SqlitePoolOptions::new()
        .max_connections(effective_max_conns)
        .connect_with(opts)
        .await?;

    MIGRATOR.run(&pool).await?;
    tracing::info!(
        target: "kbots_db",
        url = %cfg.url,
        in_memory = is_memory,
        wal = !is_memory,
        max_connections = effective_max_conns,
        duration_ms = started.elapsed().as_millis() as u64,
        "SQLite database connected and migrations verified"
    );
    Ok(pool)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sqlite_wal_and_foreign_keys_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let pool = connect_and_migrate(&DbConfig::from_path(&db_path))
            .await
            .unwrap();

        let journal_mode: (String,) = sqlx::query_as("PRAGMA journal_mode;")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(journal_mode.0.to_lowercase(), "wal");

        let fk: (i64,) = sqlx::query_as("PRAGMA foreign_keys;")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(fk.0, 1);

        let busy: (i64,) = sqlx::query_as("PRAGMA busy_timeout;")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(busy.0, 5000);
    }

    #[tokio::test]
    async fn fts5_memory_triggers_and_tenant_isolation() {
        let pool = connect_and_migrate(&DbConfig::in_memory()).await.unwrap();
        let ws_a = repos::create_workspace(&pool, "Alpha", "alpha")
            .await
            .unwrap();
        let ws_b = repos::create_workspace(&pool, "Beta", "beta")
            .await
            .unwrap();

        let bot_a = repos::create_bot(
            &pool,
            repos::CreateBotParams {
                workspace_id: &ws_a.id,
                name: "Bot A",
                description: "",
                system_prompt: "",
                harness_type: "emulator",
                harness_model: None,
                harness_config_json: "{}",
                sandbox_provider: "emulator_cua",
                sandbox_config_json: "{}",
            },
        )
        .await
        .unwrap();

        // Cross-workspace negative check
        assert!(repos::get_bot(&pool, &ws_b.id, &bot_a.id).await.is_err());
        assert!(repos::delete_bot(&pool, &ws_b.id, &bot_a.id).await.is_err());

        // FTS5 insert, update, search, delete
        repos::upsert_bot_memory(
            &pool,
            &ws_a.id,
            &bot_a.id,
            "deploy_guide",
            "Use cargo build release for kbots",
            "[\"ops\"]",
        )
        .await
        .unwrap();
        let hits = repos::search_bot_memories_fts(&pool, &ws_a.id, &bot_a.id, "cargo release", 10)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, "deploy_guide");

        // Update triggers FTS reindex
        repos::upsert_bot_memory(
            &pool,
            &ws_a.id,
            &bot_a.id,
            "deploy_guide",
            "Updated kubernetes helm chart",
            "[\"ops\"]",
        )
        .await
        .unwrap();
        assert!(
            repos::search_bot_memories_fts(&pool, &ws_a.id, &bot_a.id, "cargo", 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            repos::search_bot_memories_fts(&pool, &ws_a.id, &bot_a.id, "kubernetes", 10)
                .await
                .unwrap()
                .len(),
            1
        );

        // Delete removes from FTS
        repos::delete_bot_memory(&pool, &ws_a.id, &bot_a.id, "deploy_guide")
            .await
            .unwrap();
        assert!(
            repos::search_bot_memories_fts(&pool, &ws_a.id, &bot_a.id, "kubernetes", 10)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
