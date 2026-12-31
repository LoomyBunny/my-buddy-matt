use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use notify::{RecursiveMode, Watcher};
use notify_types::event::{AccessKind, AccessMode, Event, EventKind, MetadataKind, ModifyKind};
use sqlx::SqlitePool;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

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

async fn finish_derived_data(
    pool: &SqlitePool,
    succeeded: bool,
    weights: &MixWeights,
    options: &UpNextOptions,
    worker_token: &str,
) {
    // Scan completion is a Metadata boundary only. It never marks sonic
    // Enrichment clean and never opts a User into audio analysis.
    tracing::info!("[DEBUG-flake] derived-data preparation started worker_token={worker_token}");
    if succeeded {
        if let Err(error) = up_next::process_after_scan(pool, weights, options, worker_token).await
        {
            tracing::error!(%error, "Up Next preparation failed");
        }
    } else if let Err(error) =
        up_next::mark_scan_failed(pool, worker_token, "Library scan failed").await
    {
        tracing::error!(%error, "failed to fence prepared Up Next data after scan failure");
    }
    tracing::info!("[DEBUG-flake] derived-data preparation finished worker_token={worker_token}");
}

/// Run one local Library scan and, only after it commits successfully, prepare
/// persistent Up Next lists. Low-level scanner users can still call this directly
/// without invoking the persistent filesystem scheduler.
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
    finish_derived_data(&pool, succeeded, &weights, &up_next_options, &worker_token).await;
}

#[derive(Debug, Clone, Copy)]
pub struct ScanSchedule {
    pub event_debounce: Duration,
    pub reconcile_interval: Duration,
}

impl Default for ScanSchedule {
    fn default() -> Self {
        Self {
            event_debounce: Duration::from_millis(250),
            reconcile_interval: Duration::from_secs(300),
        }
    }
}

/// Cloneable entry point shared by startup, filesystem events, periodic
/// reconciliation, and manual rescans. Library discovery and Metadata updates are
/// always enabled; sonic Enrichment is deliberately not part of this scheduler.
#[derive(Clone)]
pub struct ScanScheduler {
    pool: SqlitePool,
    music_dir: PathBuf,
    options: ScanOptions,
    up_next_options: UpNextOptions,
    weights: MixWeights,
    coordinator: Arc<ScanCoordinator>,
    schedule: ScanSchedule,
    debounce_generation: Arc<AtomicU64>,
}

impl ScanScheduler {
    pub fn new(
        pool: SqlitePool,
        music_dir: PathBuf,
        options: ScanOptions,
        up_next_options: UpNextOptions,
        weights: MixWeights,
        coordinator: Arc<ScanCoordinator>,
        schedule: ScanSchedule,
    ) -> Self {
        Self {
            pool,
            music_dir,
            options,
            up_next_options,
            weights,
            coordinator,
            schedule,
            debounce_generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Request an immediate scan. If a Library scan is active, its result is
    /// coalesced into one pending follow-up instead of starting an overlapping scan.
    pub async fn request(&self) -> Result<bool> {
        self.debounce_generation.fetch_add(1, Ordering::SeqCst);
        self.request_now().await
    }

    /// Request a scan after a quiet period. Only the latest event in a burst keeps
    /// its timer, preventing create/write/close notifications from causing a scan
    /// storm while a file is being ingested.
    pub fn request_background(&self) {
        let generation = self
            .debounce_generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        let scheduler = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(scheduler.schedule.event_debounce).await;
            if scheduler.debounce_generation.load(Ordering::SeqCst) != generation {
                return;
            }
            if let Err(error) = scheduler.request_now().await {
                tracing::error!(%error, "failed to start filesystem-triggered Library scan");
            }
        });
    }

    /// Periodically reconcile even when no filesystem event is delivered. This is
    /// required for network mounts whose remote-client changes are invisible to
    /// local watcher APIs. The first check occurs after one full interval.
    pub fn spawn_periodic_reconciliation(&self) -> ScannerBackgroundTask {
        let scheduler = self.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::time::sleep(scheduler.schedule.reconcile_interval).await;
                scheduler.request_background();
            }
        });
        ScannerBackgroundTask { task }
    }

    async fn request_now(&self) -> Result<bool> {
        // [DEBUG-flake] temporary scan-trigger tracing
        tracing::info!("[DEBUG-flake] request_now called");
        if !self.coordinator.request() {
            tracing::info!("[DEBUG-flake] request_now coalesced into pending follow-up");
            return Ok(false);
        }
        let worker_token = match begin_scan(&self.pool).await {
            Ok(worker_token) => worker_token,
            Err(error) => {
                self.coordinator.finish();
                return Err(error);
            }
        };
        let scheduler = self.clone();
        tokio::spawn(async move {
            scheduler.run_scheduled(worker_token).await;
        });
        Ok(true)
    }

    fn run_scheduled(self, worker_token: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
            let succeeded = library::run_scan(
                self.pool.clone(),
                self.music_dir.clone(),
                self.options.clone(),
            )
            .await;

            // Release the Library guard before derived-data preparation, preserving
            // the existing ability to fence an older Up Next worker with a newer scan.
            // If events arrived during the scan, start their single follow-up now.
            if self.coordinator.finish_and_take_pending() {
                match begin_scan(&self.pool).await {
                    Ok(next_token) => {
                        let next = self.clone();
                        tokio::spawn(async move {
                            next.run_scheduled(next_token).await;
                        });
                    }
                    Err(error) => {
                        self.coordinator.finish();
                        tracing::error!(%error, "failed to start queued Library scan");
                    }
                }
            }

            finish_derived_data(
                &self.pool,
                succeeded,
                &self.weights,
                &self.up_next_options,
                &worker_token,
            )
            .await;
        })
    }
}

/// Owns a background scanner task for the same lifetime as the HTTP server.
pub struct ScannerBackgroundTask {
    task: JoinHandle<()>,
}

impl Drop for ScannerBackgroundTask {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
enum WatchState {
    Library,
    Parent(PathBuf),
}

type WatcherSetup = (
    notify::RecommendedWatcher,
    WatchState,
    mpsc::UnboundedReceiver<notify::Result<Event>>,
);

fn create_library_watcher(music_dir: &Path) -> Result<WatcherSetup> {
    let (sender, receiver) = mpsc::unbounded_channel::<notify::Result<Event>>();
    let mut watcher = notify::recommended_watcher(move |event| {
        let _ = sender.send(event);
    })
    .context("failed to create Library filesystem watcher")?;

    let parent = music_dir
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let state = if music_dir.is_dir() {
        watcher
            .watch(music_dir, RecursiveMode::Recursive)
            .with_context(|| format!("failed to watch Library {}", music_dir.display()))?;
        WatchState::Library
    } else {
        watcher
            .watch(&parent, RecursiveMode::NonRecursive)
            .with_context(|| {
                format!(
                    "failed to watch parent {} for missing Library {}",
                    parent.display(),
                    music_dir.display()
                )
            })?;
        WatchState::Parent(parent)
    };
    Ok((watcher, state, receiver))
}

/// Watch the Library recursively, or watch its parent until a missing Library
/// folder is created. The initial watch is installed before the initial scan so
/// changes during that scan are queued rather than lost. Recursive setup runs on
/// the blocking pool so a large network Library cannot stall HTTP worker tasks.
pub async fn watch_library(
    music_dir: &Path,
    scheduler: ScanScheduler,
) -> Result<ScannerBackgroundTask> {
    let setup_dir = music_dir.to_path_buf();
    let (watcher, state, mut receiver) =
        tokio::task::spawn_blocking(move || create_library_watcher(&setup_dir))
            .await
            .context("Library watcher setup task failed")??;

    let music_dir = music_dir.to_path_buf();
    let task = tokio::spawn(async move {
        let mut watcher = watcher;
        let mut state = state;
        while let Some(result) = receiver.recv().await {
            match result {
                Ok(event) => {
                    let library_exists = tokio::fs::metadata(&music_dir)
                        .await
                        .map(|metadata| metadata.is_dir())
                        .unwrap_or(false);
                    match state.clone() {
                        WatchState::Library if !library_exists => {
                            let parent = music_dir
                                .parent()
                                .unwrap_or_else(|| Path::new("."))
                                .to_path_buf();
                            match watcher.watch(&parent, RecursiveMode::NonRecursive) {
                                Ok(()) => {
                                    if let Err(error) = watcher.unwatch(&music_dir) {
                                        tracing::debug!(%error, "removed Library watch was already absent");
                                    }
                                    state = WatchState::Parent(parent);
                                }
                                Err(error) => {
                                    tracing::error!(%error, "failed to watch parent after Library removal");
                                }
                            }
                            scheduler.request_background();
                        }
                        WatchState::Parent(parent) if library_exists => {
                            match watcher.watch(&music_dir, RecursiveMode::Recursive) {
                                Ok(()) => {
                                    if let Err(error) = watcher.unwatch(&parent) {
                                        tracing::debug!(%error, "parent watch was already absent");
                                    }
                                    state = WatchState::Library;
                                }
                                Err(error) => {
                                    tracing::error!(%error, "failed to attach recreated Library watch");
                                }
                            }
                            // Reconcile after attaching so files created between the
                            // parent notification and recursive watch are included.
                            scheduler.request_background();
                        }
                        WatchState::Library => {
                            if is_library_change(&event) {
                                tracing::info!(
                                    "[DEBUG-flake] watcher requested scan kind={:?} paths={:?}",
                                    event.kind,
                                    event.paths
                                );
                                scheduler.request_background();
                            }
                        }
                        WatchState::Parent(_) => {}
                    }
                }
                Err(error) => {
                    // Overflow and backend errors can discard event details. A full
                    // reconciliation is safer than pretending the Library is clean.
                    tracing::error!(%error, "Library filesystem watcher error");
                    scheduler.request_background();
                }
            }
        }
    });

    Ok(ScannerBackgroundTask { task })
}

/// Ignore read-side notifications so scanning does not schedule itself. Unknown
/// mutations remain eligible for reconciliation rather than being silently lost.
fn is_library_change(event: &Event) -> bool {
    match event.kind {
        EventKind::Any | EventKind::Create(_) | EventKind::Remove(_) | EventKind::Other => true,
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
        EventKind::Access(_) => false,
        EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime)) => false,
        EventKind::Modify(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use notify_types::event::{CreateKind, DataChange, RemoveKind, RenameMode};

    use super::*;

    #[test]
    fn scan_requests_coalesce_without_losing_a_follow_up() {
        let coordinator = ScanCoordinator::new(false);
        assert!(coordinator.request());
        assert!(!coordinator.request());
        assert!(!coordinator.request());

        assert!(coordinator.finish_and_take_pending());
        assert!(!coordinator.request());
        assert!(coordinator.finish_and_take_pending());
        assert!(!coordinator.finish_and_take_pending());

        assert!(coordinator.request());
        coordinator.finish();
        assert!(coordinator.request());
        coordinator.finish();
    }

    #[tokio::test]
    async fn periodic_reconciliation_ingests_without_a_filesystem_watcher() {
        fs::create_dir_all("/tmp/opencode").unwrap();
        let temp = tempfile::Builder::new()
            .prefix("scan-periodic-")
            .tempdir_in("/tmp/opencode")
            .unwrap();
        let music_dir = temp.path().join("music");
        let data_dir = temp.path().join("data");
        fs::create_dir_all(&music_dir).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/track.flac");
        fs::copy(&fixture, music_dir.join("one.flac")).unwrap();

        let pool = db::open(&data_dir).await.unwrap();
        let scheduler = ScanScheduler::new(
            pool.clone(),
            music_dir.clone(),
            ScanOptions {
                batch_size: 25,
                batch_delay: Duration::ZERO,
                test_gate_dir: None,
            },
            UpNextOptions::default(),
            MixWeights::default(),
            Arc::new(ScanCoordinator::new(false)),
            ScanSchedule {
                event_debounce: Duration::ZERO,
                reconcile_interval: Duration::from_millis(50),
            },
        );
        assert!(scheduler.request().await.unwrap());
        wait_for_completed_media_file_count(&pool, 1).await;

        // No watch_library call exists in this test. Only the periodic task can
        // discover this second Media File.
        fs::copy(&fixture, music_dir.join("two.flac")).unwrap();
        let _periodic = scheduler.spawn_periodic_reconciliation();
        wait_for_completed_media_file_count(&pool, 2).await;
    }

    async fn wait_for_completed_media_file_count(pool: &SqlitePool, expected: i64) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let (state, count) = sqlx::query_as::<_, (String, i64)>(
                "SELECT (SELECT state FROM scan_status WHERE id = 1), \
                 (SELECT COUNT(*) FROM media_files)",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            if state == "completed" && count == expected {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "scan did not reach completed with {expected} Media Files; state={state}, count={count}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[test]
    fn filesystem_filter_accepts_mutations_but_not_reads() {
        for kind in [
            EventKind::Access(AccessKind::Read),
            EventKind::Access(AccessKind::Close(AccessMode::Read)),
            EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime)),
        ] {
            assert!(!is_library_change(&Event::new(kind)), "{kind:?}");
        }

        for kind in [
            EventKind::Any,
            EventKind::Other,
            EventKind::Create(CreateKind::File),
            EventKind::Remove(RemoveKind::File),
            EventKind::Access(AccessKind::Close(AccessMode::Write)),
            EventKind::Modify(ModifyKind::Any),
            EventKind::Modify(ModifyKind::Data(DataChange::Content)),
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            EventKind::Modify(ModifyKind::Metadata(MetadataKind::WriteTime)),
            EventKind::Modify(ModifyKind::Metadata(MetadataKind::Permissions)),
            EventKind::Modify(ModifyKind::Other),
        ] {
            assert!(is_library_change(&Event::new(kind)), "{kind:?}");
        }
    }
}
