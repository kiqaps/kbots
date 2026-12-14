use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Pool, Sqlite};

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
    let mut opts = SqliteConnectOptions::from_str(&cfg.url)?
        .create_if_missing(true)
        .foreign_keys(true)
        .busy_timeout(Duration::from_millis(5000))
        .synchronous(SqliteSynchronous::Normal);

    if !is_memory {
        opts = opts.journal_mode(SqliteJournalMode::Wal);
    }

    let pool = SqlitePoolOptions::new()
        .max_connections(if is_memory {
            1
        } else {
            cfg.max_connections.max(1)
        })
        .connect_with(opts)
        .await?;

    MIGRATOR.run(&pool).await?;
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
    async fn sqlite_in_memory_migrations_run() {
        let pool = connect_and_migrate(&DbConfig::in_memory()).await.unwrap();
        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM _kbots_meta")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count.0, 0);
    }
}
