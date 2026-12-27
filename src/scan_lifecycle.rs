use std::path::PathBuf;

use anyhow::Result;
use sqlx::SqlitePool;

use crate::library::{self, ScanOptions};
use crate::mixes::MixWeights;
use crate::up_next::{self, UpNextOptions};

/// Start both sides of the scan lifecycle. The Library remains browsable while
/// old prepared lists are explicitly fenced as stale.
pub async fn begin_scan(pool: &SqlitePool) -> Result<()> {
    library::begin_scan(pool).await?;
    up_next::mark_scan_started(pool).await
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
) {
    let succeeded = library::run_scan(pool.clone(), music_dir, options).await;
    if succeeded {
        if let Err(error) = up_next::process_after_scan(&pool, &weights, &up_next_options).await {
            tracing::error!(%error, "Up Next preparation failed");
        }
    } else if let Err(error) = up_next::mark_scan_failed(&pool, "Library scan failed").await {
        tracing::error!(%error, "failed to fence prepared Up Next data after scan failure");
    }
}
