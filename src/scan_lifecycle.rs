use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use sqlx::SqlitePool;

use crate::db;
use crate::library::{self, ScanCoordinator, ScanOptions};
use crate::mixes::MixWeights;
use crate::up_next::{self, UpNextOptions};

/// Start both sides of the scan lifecycle in one transaction. The Library remains
/// browsable while old prepared lists are atomically fenced as stale.
pub async fn begin_scan(pool: &SqlitePool) -> Result<String> {
    let worker_token = sqlx::query_scalar::<_, String>("SELECT lower(hex(randomblob(16)))")
        .fetch_one(pool)
        .await?;
    let mut tx = db::begin_immediate(pool).await?;
    library::begin_scan_tx(&mut tx).await?;
    up_next::mark_scan_started_tx(&mut tx, &worker_token).await?;
    tx.commit().await?;
    Ok(worker_token)
}

/// Run the local Library scan and, only after it commits successfully, prepare
/// persistent Up Next lists. Low-level scanner users can still call
/// `library::run_scan` directly without invoking recommendation work.
pub async fn run_scan(
    pool: SqlitePool,
    music_dir: PathBuf,
    options: ScanOptions,
    up_next_options: UpNextOptions,
    weights: MixWeights,
    coordinator: Arc<ScanCoordinator>,
    worker_token: String,
) {
    let succeeded = library::run_scan(pool.clone(), music_dir, options).await;
    // The coordinator guards Library scans, not derived-data preparation. The
    // attempt token fences older workers and failure recording across overlap.
    coordinator.finish();
    if succeeded {
        if let Err(error) =
            up_next::process_after_scan(&pool, &weights, &up_next_options, &worker_token).await
        {
            tracing::error!(%error, "Up Next preparation failed");
        }
    } else if let Err(error) =
        up_next::mark_scan_failed(&pool, &worker_token, "Library scan failed").await
    {
        tracing::error!(%error, "failed to fence prepared Up Next data after scan failure");
    }
}
