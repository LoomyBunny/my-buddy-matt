use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Sqlite, SqlitePool, Transaction};

pub const DATABASE_FILENAME: &str = "app.db";
pub const HOST_ROLE: &str = "host";

pub async fn open(data_dir: &Path) -> Result<SqlitePool> {
    std::fs::create_dir_all(data_dir)
        .with_context(|| format!("failed to create data directory {}", data_dir.display()))?;

    let database_path = data_dir.join(DATABASE_FILENAME);
    let options = SqliteConnectOptions::new()
        .filename(&database_path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .with_context(|| {
            format!(
                "failed to open SQLite database at {}",
                database_path.display()
            )
        })?;

    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .context("failed to run database migrations")?;

    ensure_default_host(&pool).await?;

    Ok(pool)
}

/// Begin a write transaction before any reads. Deferred SQLite transactions
/// can otherwise be invalidated by a concurrent commit before their first write.
pub async fn begin_immediate(pool: &SqlitePool) -> Result<Transaction<'_, Sqlite>> {
    pool.begin_with("BEGIN IMMEDIATE")
        .await
        .context("failed to begin immediate SQLite transaction")
}

async fn ensure_default_host(pool: &SqlitePool) -> Result<()> {
    sqlx::query(
        "INSERT INTO users (display_name, role) \
         SELECT 'Host', ? \
         WHERE NOT EXISTS (SELECT 1 FROM users WHERE role = ?)",
    )
    .bind(HOST_ROLE)
    .bind(HOST_ROLE)
    .execute(pool)
    .await
    .context("failed to initialize the default Host User")?;

    Ok(())
}
