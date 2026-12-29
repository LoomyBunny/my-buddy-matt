use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result};
use lofty::prelude::*;
use lofty::tag::{ItemKey, Tag};
use sha2::{Digest, Sha256};
use sqlx::{Sqlite, SqlitePool, Transaction};
use unicode_casefold::UnicodeCaseFold;

use crate::metadata_tags::TagObservation;
use unicode_normalization::UnicodeNormalization;

pub const UNKNOWN_ARTIST: &str = "Unknown Artist";
pub const UNKNOWN_ALBUM: &str = "Unknown Album";
pub const UNKNOWN_TRACK: &str = "Unknown Track";

const SUPPORTED_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "aac", "m4a", "ogg", "oga", "opus", "wav", "aiff", "aif",
];

#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub batch_size: usize,
    pub batch_delay: Duration,
    pub test_gate_dir: Option<PathBuf>,
}

#[derive(Debug, Default)]
struct ScanCoordinatorState {
    running: bool,
    pending: bool,
}

/// Serializes Library scans and remembers requests that arrive during a scan.
/// Derived-data preparation remains outside this guard, as before.
pub struct ScanCoordinator {
    state: Mutex<ScanCoordinatorState>,
}

impl ScanCoordinator {
    pub fn new(running: bool) -> Self {
        Self {
            state: Mutex::new(ScanCoordinatorState {
                running,
                pending: false,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, ScanCoordinatorState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Claim a scan, or mark one as pending when another scan is running.
    /// Returns true only to the caller that owns the new scan.
    pub fn request(&self) -> bool {
        let mut state = self.state();
        if state.running {
            state.pending = true;
            false
        } else {
            state.running = true;
            state.pending = false;
            true
        }
    }

    pub fn finish(&self) {
        self.state().running = false;
    }

    /// Finish the active Library scan and atomically claim a queued follow-up.
    /// A true result means the caller must start that follow-up before releasing
    /// the coordinator again.
    pub fn finish_and_take_pending(&self) -> bool {
        let mut state = self.state();
        state.running = false;
        if !state.pending {
            return false;
        }
        state.pending = false;
        state.running = true;
        true
    }
}

#[derive(Debug, Clone, Default)]
struct ExtractedMetadata {
    title: String,
    artists: Vec<String>,
    album: String,
    album_artist: Option<String>,
    track_number: Option<i64>,
    disc_number: Option<i64>,
    year: Option<i64>,
    genre: Option<String>,
    genres: Vec<String>,
    duration_ms: i64,
    identity_key: Option<String>,
    identity_diagnostic: Option<String>,
    fidelity_rank: i64,
    content_sha256: String,
    identifier_observations: Vec<TagObservation>,
    identifier_import_complete: bool,
    identifier_diagnostics: Vec<String>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ScanSummary {
    pub discovered: usize,
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub skipped: usize,
    pub removed: usize,
}

#[derive(Debug)]
struct FileSnapshot {
    bytes: Vec<u8>,
    file_size: i64,
    modified_ns: i64,
}

fn read_file_snapshot(path: &Path) -> Result<FileSnapshot> {
    read_file_snapshot_with_hook(path, || {})
}

fn read_file_snapshot_with_hook(path: &Path, after_read: impl FnOnce()) -> Result<FileSnapshot> {
    // Metadata is captured on both sides of the read from the same open file
    // description. Same-length in-place writes are rejected rather than mixing
    // old bytes with new mtime or accepting torn content.
    let mut file = fs::File::open(path)?;
    let before = file.metadata()?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut bytes)?;
    after_read();
    let after = file.metadata()?;
    if modified_ns(&before) != modified_ns(&after)
        || before.len() != after.len()
        || after.len() != bytes.len() as u64
    {
        anyhow::bail!("Media File changed while it was being read; snapshot rejected");
    }
    Ok(FileSnapshot {
        file_size: after.len() as i64,
        modified_ns: modified_ns(&after),
        bytes,
    })
}

struct PendingMediaFile {
    relative_path: String,
    file_size: i64,
    modified_ns: i64,
    extracted: ExtractedMetadata,
    existing_media_file_id: Option<i64>,
    existing_track_id: Option<i64>,
    existing_identity_key: Option<String>,
}

#[derive(Default)]
struct PendingBatch {
    media_files: Vec<PendingMediaFile>,
    errors: Vec<(String, String)>,
}

enum DirectoryItem {
    Directory(PathBuf),
    AudioFile(PathBuf),
    Error(PathBuf, std::io::Error),
}

impl DirectoryItem {
    fn path(&self) -> &Path {
        match self {
            DirectoryItem::Directory(path)
            | DirectoryItem::AudioFile(path)
            | DirectoryItem::Error(path, _) => path,
        }
    }
}

pub async fn begin_scan(pool: &SqlitePool) -> Result<()> {
    let mut tx = crate::db::begin_immediate(pool)
        .await
        .context("failed to start scan status transaction")?;
    begin_scan_tx(&mut tx).await?;
    tx.commit()
        .await
        .context("failed to commit scan status transaction")?;
    Ok(())
}

pub(crate) async fn begin_scan_tx(tx: &mut Transaction<'_, Sqlite>) -> Result<()> {
    sqlx::query("DELETE FROM scan_errors")
        .execute(&mut **tx)
        .await
        .context("failed to clear scan errors")?;

    sqlx::query(
        "INSERT INTO scan_status \
         (id, state, started_at, finished_at, discovered, added, updated, unchanged, \
          skipped, removed, failure_message) \
         VALUES (1, 'scanning', strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), NULL, \
                 0, 0, 0, 0, 0, 0, NULL) \
         ON CONFLICT(id) DO UPDATE SET \
           state = 'scanning', \
           started_at = excluded.started_at, \
           finished_at = NULL, \
           discovered = 0, \
           added = 0, \
           updated = 0, \
           unchanged = 0, \
           skipped = 0, \
           removed = 0, \
           failure_message = NULL",
    )
    .execute(&mut **tx)
    .await
    .context("failed to mark scan as scanning")?;
    Ok(())
}

pub async fn run_scan(pool: SqlitePool, music_dir: PathBuf, options: ScanOptions) -> bool {
    match scan_library(&pool, &music_dir, &options).await {
        Ok(summary) => {
            tracing::info!(
                discovered = summary.discovered,
                added = summary.added,
                updated = summary.updated,
                unchanged = summary.unchanged,
                skipped = summary.skipped,
                removed = summary.removed,
                "finished Library scan"
            );
            true
        }
        Err(error) => {
            tracing::error!(%error, "Library scan failed");
            if let Err(status_error) = mark_failed(&pool, &format!("{error:#}")).await {
                tracing::error!(%status_error, "failed to record failed Library scan status");
            }
            false
        }
    }
}

async fn mark_failed(pool: &SqlitePool, message: &str) -> Result<()> {
    sqlx::query(
        "UPDATE scan_status SET \
           state = 'failed', \
           finished_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), \
           failure_message = ? \
         WHERE id = 1",
    )
    .bind(message)
    .execute(pool)
    .await
    .context("failed to mark scan as failed")?;

    Ok(())
}

async fn scan_library(
    pool: &SqlitePool,
    music_dir: &Path,
    options: &ScanOptions,
) -> Result<ScanSummary> {
    let mut summary = ScanSummary::default();
    let mut seen_paths = HashSet::new();
    let mut batch = PendingBatch::default();
    let mut processed_since_flush = 0usize;
    let mut pending_dirs = vec![music_dir.to_path_buf()];
    let mut test_gate_index = 0usize;
    wait_for_test_gate(options, test_gate_index).await?;
    test_gate_index += 1;

    while let Some(dir) = pending_dirs.pop() {
        let dir_for_task = dir.clone();
        let items_result = tokio::task::spawn_blocking(move || read_directory(&dir_for_task))
            .await
            .context("directory walker task failed")?;

        let items = match items_result {
            Ok(items) => items,
            Err(error) => {
                let message = error.to_string();
                if error.kind() != std::io::ErrorKind::NotFound {
                    preserve_path_on_io_error(pool, music_dir, &dir, &mut seen_paths, &message)
                        .await?;
                }
                batch.errors.push((relative_path(music_dir, &dir), message));
                processed_since_flush += 1;
                if processed_since_flush >= options.batch_size {
                    flush_batch_with_test_gate(
                        pool,
                        &mut summary,
                        &mut batch,
                        options,
                        &mut test_gate_index,
                    )
                    .await?;
                    processed_since_flush = 0;
                }
                continue;
            }
        };

        let mut subdirectories = Vec::new();
        for item in items {
            match item {
                DirectoryItem::Directory(path) => subdirectories.push(path),
                DirectoryItem::Error(path, error) => {
                    let message = error.to_string();
                    // An entry-level NotFound does not confirm that siblings or
                    // unvisited entries were removed. Preserve the affected path.
                    preserve_path_on_io_error(pool, music_dir, &path, &mut seen_paths, &message)
                        .await?;
                    batch
                        .errors
                        .push((relative_path(music_dir, &path), message));
                    processed_since_flush += 1;
                }
                DirectoryItem::AudioFile(path) => {
                    summary.discovered += 1;
                    processed_since_flush += 1;
                    process_audio_file(
                        pool,
                        music_dir,
                        &path,
                        &mut summary,
                        &mut seen_paths,
                        &mut batch,
                    )
                    .await?;
                }
            }

            if processed_since_flush >= options.batch_size {
                flush_batch_with_test_gate(
                    pool,
                    &mut summary,
                    &mut batch,
                    options,
                    &mut test_gate_index,
                )
                .await?;
                processed_since_flush = 0;
            }
        }

        for subdirectory in subdirectories.into_iter().rev() {
            pending_dirs.push(subdirectory);
        }
    }

    if processed_since_flush > 0 || !batch.media_files.is_empty() || !batch.errors.is_empty() {
        flush_batch_with_test_gate(
            pool,
            &mut summary,
            &mut batch,
            options,
            &mut test_gate_index,
        )
        .await?;
    }

    finish_scan(pool, &mut summary, &seen_paths).await?;
    Ok(summary)
}

async fn flush_batch_with_test_gate(
    pool: &SqlitePool,
    summary: &mut ScanSummary,
    batch: &mut PendingBatch,
    options: &ScanOptions,
    test_gate_index: &mut usize,
) -> Result<()> {
    flush_batch(pool, summary, batch).await?;
    wait_for_test_gate(options, *test_gate_index).await?;
    *test_gate_index += 1;
    pause_for_tests(options.batch_delay).await;
    Ok(())
}

async fn wait_for_test_gate(options: &ScanOptions, index: usize) -> Result<()> {
    let Some(dir) = &options.test_gate_dir else {
        return Ok(());
    };

    // Test-only synchronization: publish waiting-N, then wait for release-N.
    fs::create_dir_all(dir).with_context(|| {
        format!(
            "failed to create scan test gate directory {}",
            dir.display()
        )
    })?;
    let waiting = dir.join(format!("waiting-{index}"));
    let release = dir.join(format!("release-{index}"));
    fs::write(&waiting, b"waiting").with_context(|| {
        format!(
            "failed to write scan test gate marker {}",
            waiting.display()
        )
    })?;
    while !release.exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

async fn pause_for_tests(delay: Duration) {
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
}

async fn mark_identifier_incomplete(
    pool: &SqlitePool,
    media_file_id: Option<i64>,
    message: &str,
) -> Result<()> {
    if let Some(media_file_id) = media_file_id {
        sqlx::query(
            "UPDATE media_files SET identifier_version = 2, identity_diagnostic = ? WHERE id = ?",
        )
        .bind(message)
        .bind(media_file_id)
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn preserve_path_on_io_error(
    pool: &SqlitePool,
    music_dir: &Path,
    path: &Path,
    seen_paths: &mut HashSet<String>,
    message: &str,
) -> Result<()> {
    let relative = relative_path(music_dir, path);
    let directory_prefix = (relative != ".").then(|| format!("{relative}/"));
    let stored = sqlx::query_as::<_, (i64, String)>("SELECT id, path FROM media_files")
        .fetch_all(pool)
        .await
        .context("failed to list Media Files after an I/O error")?;
    for (media_file_id, stored_path) in stored {
        let affected = relative == "."
            || stored_path == relative
            || directory_prefix
                .as_ref()
                .is_some_and(|prefix| stored_path.starts_with(prefix));
        if affected {
            seen_paths.insert(stored_path);
            mark_identifier_incomplete(pool, Some(media_file_id), message).await?;
        }
    }
    Ok(())
}

async fn process_audio_file(
    pool: &SqlitePool,
    music_dir: &Path,
    path: &Path,
    summary: &mut ScanSummary,
    seen_paths: &mut HashSet<String>,
    batch: &mut PendingBatch,
) -> Result<()> {
    let relative = relative_path(music_dir, path);
    let existing = sqlx::query_as::<_, (i64, i64, i64, i64, Option<String>, i64, i64)>(
        "SELECT mf.id, mf.track_id, mf.file_size, mf.modified_ns, t.normalized_identity_key, \
         mf.genres_version, mf.identifier_version \
         FROM media_files mf JOIN tracks t ON t.id = mf.track_id \
         WHERE mf.path = ?",
    )
    .bind(&relative)
    .fetch_optional(pool)
    .await
    .with_context(|| format!("failed to look up Media File {relative}"))?;

    let path_for_metadata = path.to_path_buf();
    let metadata = match tokio::task::spawn_blocking(move || fs::metadata(&path_for_metadata))
        .await
        .context("file metadata task failed")?
    {
        Ok(metadata) => metadata,
        Err(error) => {
            let message = error.to_string();
            if error.kind() != std::io::ErrorKind::NotFound {
                // Only a confirmed NotFound may make an existing row unseen and
                // therefore removable. Preserve and quarantine on every other I/O error.
                seen_paths.insert(relative.clone());
                mark_identifier_incomplete(pool, existing.as_ref().map(|row| row.0), &message)
                    .await?;
            }
            summary.skipped += 1;
            batch.errors.push((relative, message));
            return Ok(());
        }
    };

    let file_size = metadata.len() as i64;
    let modified_ns = modified_ns(&metadata);

    if let Some((_, _, existing_size, existing_modified, _, genres_version, identifier_version)) =
        &existing
        && *existing_size == file_size
        && *existing_modified == modified_ns
        && *genres_version > 0
        && *identifier_version == 1
    {
        summary.unchanged += 1;
        seen_paths.insert(relative);
        return Ok(());
    }

    // Mark the path seen before any fallible snapshot/parser work. A malformed
    // secondary frame must never delete an existing Library row or valid evidence.
    seen_paths.insert(relative.clone());
    let path_for_snapshot = path.to_path_buf();
    let snapshot = match tokio::task::spawn_blocking(move || read_file_snapshot(&path_for_snapshot))
        .await
        .context("file snapshot task failed")?
    {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let message = format!("{error:#}");
            mark_identifier_incomplete(pool, existing.as_ref().map(|row| row.0), &message).await?;
            summary.skipped += 1;
            batch.errors.push((relative, message));
            return Ok(());
        }
    };
    let file_size = snapshot.file_size;
    let modified_ns = snapshot.modified_ns;
    let path_for_extraction = path.to_path_buf();
    let extracted = match tokio::task::spawn_blocking(move || {
        let file_type =
            lofty::file::FileType::from_path(&path_for_extraction).with_context(|| {
                format!(
                    "unsupported Media File type {}",
                    path_for_extraction.display()
                )
            })?;
        extract_metadata(&path_for_extraction, &snapshot.bytes, file_type)
    })
    .await
    .context("metadata extraction task failed")?
    {
        Ok(extracted) => extracted,
        Err(error) => {
            let message = format!("{error:#}");
            mark_identifier_incomplete(pool, existing.as_ref().map(|row| row.0), &message).await?;
            summary.skipped += 1;
            batch.errors.push((relative, message));
            return Ok(());
        }
    };
    for diagnostic in &extracted.identifier_diagnostics {
        batch.errors.push((relative.clone(), diagnostic.clone()));
    }
    if !extracted.identifier_import_complete && extracted.identifier_diagnostics.is_empty() {
        batch.errors.push((
            relative.clone(),
            "identifier import incomplete; previous observations are preserved where present"
                .into(),
        ));
    }

    batch.media_files.push(PendingMediaFile {
        relative_path: relative,
        file_size,
        modified_ns,
        extracted,
        existing_media_file_id: existing.as_ref().map(|row| row.0),
        existing_track_id: existing.as_ref().map(|row| row.1),
        existing_identity_key: existing.and_then(|row| row.4),
    });

    Ok(())
}

async fn flush_batch(
    pool: &SqlitePool,
    summary: &mut ScanSummary,
    batch: &mut PendingBatch,
) -> Result<()> {
    let mut tx = crate::db::begin_immediate(pool)
        .await
        .context("failed to start scan batch transaction")?;

    for pending in batch.media_files.drain(..) {
        persist_media_file(&mut tx, pending, summary).await?;
    }

    for (path, message) in batch.errors.drain(..) {
        sqlx::query("INSERT INTO scan_errors (path, message) VALUES (?, ?)")
            .bind(path)
            .bind(message)
            .execute(&mut *tx)
            .await
            .context("failed to record scan error")?;
    }

    update_scan_progress(&mut tx, summary).await?;
    tx.commit()
        .await
        .context("failed to commit scan batch transaction")?;
    Ok(())
}

async fn persist_media_file(
    tx: &mut Transaction<'_, Sqlite>,
    pending: PendingMediaFile,
    summary: &mut ScanSummary,
) -> Result<()> {
    if let (Some(media_file_id), Some(track_id)) =
        (pending.existing_media_file_id, pending.existing_track_id)
    {
        if !pending.extracted.identifier_import_complete {
            // Preserve the entire previous snapshot, including identity, hash,
            // Tags, and observations. Only the incomplete state/diagnostic changes.
            sqlx::query(
                "UPDATE media_files SET identifier_version = 2, identity_diagnostic = ? WHERE id = ?",
            )
            .bind("identifier import incomplete; previous snapshot retained")
            .bind(media_file_id)
            .execute(&mut **tx)
            .await
            .with_context(|| format!("failed to mark incomplete Media File {}", pending.relative_path))?;
            summary.updated += 1;
            return Ok(());
        }
        if pending.existing_identity_key == pending.extracted.identity_key {
            sqlx::query(
                "UPDATE media_files SET \
                   file_size = ?, modified_ns = ?, identity_diagnostic = ?, fidelity_rank = ?, \
                   genres_version = 1, identifier_version = 1, content_sha256 = ?, \
                   updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                 WHERE id = ?",
            )
            .bind(pending.file_size)
            .bind(pending.modified_ns)
            .bind(&pending.extracted.identity_diagnostic)
            .bind(pending.extracted.fidelity_rank)
            .bind(&pending.extracted.content_sha256)
            .bind(media_file_id)
            .execute(&mut **tx)
            .await
            .with_context(|| format!("failed to update Media File {}", pending.relative_path))?;
            replace_media_file_genres(tx, media_file_id, &pending.extracted.genres).await?;
            replace_identifier_observations(tx, media_file_id, &pending).await?;
            summary.updated += 1;
            refresh_preferred(tx, track_id).await?;
            refresh_track_genre(tx, track_id).await?;
            refresh_track_genres(tx, track_id).await?;
            return Ok(());
        }

        // A changed identity is a new insertion for deduplication purposes.
        // Remove only the old Media File row; its Track and Full Listens remain.
        sqlx::query("DELETE FROM media_files WHERE id = ?")
            .bind(media_file_id)
            .execute(&mut **tx)
            .await
            .with_context(|| format!("failed to replace Media File {}", pending.relative_path))?;
        refresh_preferred(tx, track_id).await?;
        refresh_track_genre(tx, track_id).await?;
        refresh_track_genres(tx, track_id).await?;

        let new_track_id = find_or_create_track(tx, &pending.extracted).await?;
        insert_media_file(tx, &pending, new_track_id).await?;
        summary.updated += 1;
        refresh_preferred(tx, new_track_id).await?;
        refresh_track_genre(tx, new_track_id).await?;
        refresh_track_genres(tx, new_track_id).await?;
        return Ok(());
    }

    let track_id = find_or_create_track(tx, &pending.extracted).await?;
    insert_media_file(tx, &pending, track_id).await?;
    summary.added += 1;
    refresh_preferred(tx, track_id).await?;
    refresh_track_genre(tx, track_id).await?;
    refresh_track_genres(tx, track_id).await?;
    Ok(())
}

async fn insert_media_file(
    tx: &mut Transaction<'_, Sqlite>,
    pending: &PendingMediaFile,
    track_id: i64,
) -> Result<()> {
    let media_file_id = sqlx::query(
        "INSERT INTO media_files \
         (track_id, path, identity_diagnostic, file_size, modified_ns, fidelity_rank, \
          genres_version, identifier_version, content_sha256) \
         VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?)",
    )
    .bind(track_id)
    .bind(&pending.relative_path)
    .bind(&pending.extracted.identity_diagnostic)
    .bind(pending.file_size)
    .bind(pending.modified_ns)
    .bind(pending.extracted.fidelity_rank)
    .bind(if pending.extracted.identifier_import_complete {
        1
    } else {
        2
    })
    .bind(&pending.extracted.content_sha256)
    .execute(&mut **tx)
    .await
    .with_context(|| format!("failed to insert Media File {}", pending.relative_path))?
    .last_insert_rowid();
    replace_media_file_genres(tx, media_file_id, &pending.extracted.genres).await?;
    replace_identifier_observations(tx, media_file_id, pending).await?;
    Ok(())
}

async fn replace_identifier_observations(
    tx: &mut Transaction<'_, Sqlite>,
    media_file_id: i64,
    pending: &PendingMediaFile,
) -> Result<()> {
    if !pending.extracted.identifier_import_complete && pending.existing_media_file_id.is_some() {
        return Ok(());
    }
    sqlx::query("DELETE FROM media_file_identifier_observations WHERE media_file_id = ?")
        .bind(media_file_id)
        .execute(&mut **tx)
        .await
        .context("failed to clear previous identifier observations")?;
    for observation in &pending.extracted.identifier_observations {
        sqlx::query(
            "INSERT INTO media_file_identifier_observations \
             (media_file_id, value_order, tag_format, namespace, key, value, value_hex, \
              identifier_kind, is_valid, validation_error, file_size, modified_ns, \
              content_sha256, scanned_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, \
                     strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
        )
        .bind(media_file_id)
        .bind(observation.value_order as i64)
        .bind(&observation.tag_format)
        .bind(&observation.namespace)
        .bind(&observation.key)
        .bind(&observation.value)
        .bind(&observation.value_hex)
        .bind(observation.identifier_kind.as_str())
        .bind(observation.is_valid)
        .bind(&observation.validation_error)
        .bind(pending.file_size)
        .bind(pending.modified_ns)
        .bind(&pending.extracted.content_sha256)
        .execute(&mut **tx)
        .await
        .with_context(|| {
            format!("failed to store identifier observation for Media File {media_file_id}")
        })?;
    }
    Ok(())
}

async fn replace_media_file_genres(
    tx: &mut Transaction<'_, Sqlite>,
    media_file_id: i64,
    genres: &[String],
) -> Result<()> {
    sqlx::query("DELETE FROM media_file_genres WHERE media_file_id = ?")
        .bind(media_file_id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("failed to clear genres for Media File {media_file_id}"))?;

    for (position, raw_value) in genres.iter().enumerate() {
        let normalized_value = normalize_component(raw_value);
        if normalized_value.is_empty() {
            continue;
        }
        sqlx::query(
            "INSERT INTO media_file_genres \
             (media_file_id, position, raw_value, normalized_value, source) \
             VALUES (?, ?, ?, ?, 'embedded-tag')",
        )
        .bind(media_file_id)
        .bind(position as i64)
        .bind(raw_value)
        .bind(normalized_value)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("failed to store genre for Media File {media_file_id}"))?;
    }
    Ok(())
}

async fn refresh_track_genre(tx: &mut Transaction<'_, Sqlite>, track_id: i64) -> Result<()> {
    let genre = sqlx::query_scalar::<_, String>(
        "SELECT mg.raw_value FROM media_file_genres mg \
         JOIN media_files mf ON mf.id = mg.media_file_id \
         WHERE mf.track_id = ? \
         ORDER BY CASE WHEN mf.id = (SELECT preferred_media_file_id FROM tracks WHERE id = ?) \
                       THEN 0 ELSE 1 END, mg.position, mf.id \
         LIMIT 1",
    )
    .bind(track_id)
    .bind(track_id)
    .fetch_optional(&mut **tx)
    .await
    .with_context(|| format!("failed to load display genre for Track {track_id}"))?;

    sqlx::query("UPDATE tracks SET genre = ? WHERE id = ?")
        .bind(genre)
        .bind(track_id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("failed to update display genre for Track {track_id}"))?;
    Ok(())
}

/// Rebuild the Track-level genre aggregation from all of the Track's Media
/// Files. Called after any Media File genre change so `track_genres` always
/// reflects the current normalized union across encodings. Tracks with no
/// genre tags get an explicit 'unknown' row so the absence is retained as
/// provenance rather than silently missing.
async fn refresh_track_genres(tx: &mut Transaction<'_, Sqlite>, track_id: i64) -> Result<()> {
    sqlx::query("DELETE FROM track_genres WHERE track_id = ?")
        .bind(track_id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("failed to clear track genres for Track {track_id}"))?;

    let rows = sqlx::query_as::<_, (String,)>(
        "SELECT DISTINCT mg.normalized_value FROM media_file_genres mg \
         JOIN media_files mf ON mf.id = mg.media_file_id \
         WHERE mf.track_id = ? AND mg.normalized_value <> '' \
         ORDER BY mg.normalized_value",
    )
    .bind(track_id)
    .fetch_all(&mut **tx)
    .await
    .with_context(|| format!("failed to load genres for Track {track_id}"))?;

    if rows.is_empty() {
        sqlx::query(
            "INSERT INTO track_genres (track_id, normalized_value, source) \
             VALUES (?, 'unknown', 'embedded-tag')",
        )
        .bind(track_id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("failed to store unknown genre for Track {track_id}"))?;
    } else {
        for (normalized_value,) in rows {
            sqlx::query(
                "INSERT OR IGNORE INTO track_genres (track_id, normalized_value, source) \
                 VALUES (?, ?, 'embedded-tag')",
            )
            .bind(track_id)
            .bind(&normalized_value)
            .execute(&mut **tx)
            .await
            .with_context(|| format!("failed to store genre for Track {track_id}"))?;
        }
    }
    Ok(())
}

async fn find_or_create_track(
    tx: &mut Transaction<'_, Sqlite>,
    extracted: &ExtractedMetadata,
) -> Result<i64> {
    if let Some(identity_key) = &extracted.identity_key {
        let existing =
            sqlx::query_scalar::<_, i64>("SELECT id FROM tracks WHERE normalized_identity_key = ?")
                .bind(identity_key)
                .fetch_optional(&mut **tx)
                .await
                .context("failed to look up Track identity")?;
        if let Some(track_id) = existing {
            return Ok(track_id);
        }
    }

    create_track(tx, extracted).await
}

async fn create_track(
    tx: &mut Transaction<'_, Sqlite>,
    extracted: &ExtractedMetadata,
) -> Result<i64> {
    let artists = if extracted.artists.is_empty() {
        vec![UNKNOWN_ARTIST.to_string()]
    } else {
        extracted.artists.clone()
    };
    let album_artist_name = extracted
        .album_artist
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| artists[0].clone());
    let album_title = if extracted.album.trim().is_empty() {
        UNKNOWN_ALBUM.to_string()
    } else {
        extracted.album.trim().to_string()
    };

    let album_artist_id = get_or_create_artist(tx, &album_artist_name).await?;
    let album_id = get_or_create_album(tx, &album_title, album_artist_id).await?;
    let track_id = sqlx::query(
        "INSERT INTO tracks \
         (preferred_media_file_id, normalized_identity_key, title, album_id, disc_number, \
          track_number, year, genre, duration_ms) \
         VALUES (NULL, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&extracted.identity_key)
    .bind(&extracted.title)
    .bind(album_id)
    .bind(extracted.disc_number)
    .bind(extracted.track_number)
    .bind(extracted.year)
    .bind(&extracted.genre)
    .bind(extracted.duration_ms)
    .execute(&mut **tx)
    .await
    .context("failed to insert Track")?
    .last_insert_rowid();

    for (position, artist_name) in artists.iter().enumerate() {
        let artist_id = get_or_create_artist(tx, artist_name).await?;
        sqlx::query("INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, ?)")
            .bind(track_id)
            .bind(artist_id)
            .bind(position as i64)
            .execute(&mut **tx)
            .await
            .context("failed to store Track artist credit")?;
    }

    Ok(track_id)
}

async fn refresh_preferred(tx: &mut Transaction<'_, Sqlite>, track_id: i64) -> Result<()> {
    let current = sqlx::query_as::<_, (i64, i64)>(
        "SELECT mf.id, mf.fidelity_rank \
         FROM tracks t JOIN media_files mf \
           ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id \
         WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_optional(&mut **tx)
    .await
    .context("failed to load current preferred Media File")?;

    let best = sqlx::query_as::<_, (i64, i64)>(
        "SELECT id, fidelity_rank FROM media_files \
         WHERE track_id = ? \
         ORDER BY fidelity_rank DESC, path ASC, id ASC LIMIT 1",
    )
    .bind(track_id)
    .fetch_optional(&mut **tx)
    .await
    .context("failed to select preferred Media File")?;

    let preferred_id = match (current, best) {
        (_, None) => None,
        (Some((current_id, current_rank)), Some((best_id, best_rank)))
            if current_id == best_id || current_rank >= best_rank =>
        {
            Some(current_id)
        }
        (_, Some((best_id, _))) => Some(best_id),
    };

    sqlx::query("UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?")
        .bind(preferred_id)
        .bind(track_id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("failed to update preferred Media File for Track {track_id}"))?;
    Ok(())
}

async fn finish_scan(
    pool: &SqlitePool,
    summary: &mut ScanSummary,
    seen_paths: &HashSet<String>,
) -> Result<()> {
    let mut tx = crate::db::begin_immediate(pool)
        .await
        .context("failed to start scan finalization transaction")?;

    let stored_files = sqlx::query_as::<_, (i64, i64, String)>(
        "SELECT id, track_id, path FROM media_files ORDER BY id",
    )
    .fetch_all(&mut *tx)
    .await
    .context("failed to list stored Media Files")?;
    let mut affected_tracks = HashSet::new();

    for (media_file_id, track_id, stored_path) in stored_files {
        if !seen_paths.contains(&stored_path) {
            sqlx::query("DELETE FROM media_files WHERE id = ?")
                .bind(media_file_id)
                .execute(&mut *tx)
                .await
                .with_context(|| format!("failed to remove Media File {stored_path}"))?;
            affected_tracks.insert(track_id);
            summary.removed += 1;
        }
    }

    for track_id in affected_tracks {
        refresh_preferred(&mut tx, track_id).await?;
        refresh_track_genre(&mut tx, track_id).await?;
        refresh_track_genres(&mut tx, track_id).await?;
    }

    // Tracks are deliberately retained when their last Media File disappears.
    // Routes hide tracks without a preferred (available) Media File.
    sqlx::query(
        "DELETE FROM albums WHERE NOT EXISTS \
         (SELECT 1 FROM tracks WHERE tracks.album_id = albums.id)",
    )
    .execute(&mut *tx)
    .await
    .context("failed to clean up orphaned Albums")?;
    sqlx::query(
        "DELETE FROM artists WHERE NOT EXISTS \
         (SELECT 1 FROM albums WHERE albums.album_artist_id = artists.id) \
         AND NOT EXISTS \
         (SELECT 1 FROM track_artists WHERE track_artists.artist_id = artists.id)",
    )
    .execute(&mut *tx)
    .await
    .context("failed to clean up orphaned Artists")?;

    sqlx::query(
        "UPDATE scan_status SET \
           state = 'completed', \
           finished_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), \
           discovered = ?, added = ?, updated = ?, unchanged = ?, skipped = ?, removed = ?, \
           failure_message = NULL \
         WHERE id = 1",
    )
    .bind(summary.discovered as i64)
    .bind(summary.added as i64)
    .bind(summary.updated as i64)
    .bind(summary.unchanged as i64)
    .bind(summary.skipped as i64)
    .bind(summary.removed as i64)
    .execute(&mut *tx)
    .await
    .context("failed to persist completed scan status")?;

    tx.commit()
        .await
        .context("failed to commit scan finalization transaction")?;
    Ok(())
}

async fn update_scan_progress(
    tx: &mut Transaction<'_, Sqlite>,
    summary: &ScanSummary,
) -> Result<()> {
    sqlx::query(
        "UPDATE scan_status SET \
           discovered = ?, added = ?, updated = ?, unchanged = ?, skipped = ?, removed = ? \
         WHERE id = 1",
    )
    .bind(summary.discovered as i64)
    .bind(summary.added as i64)
    .bind(summary.updated as i64)
    .bind(summary.unchanged as i64)
    .bind(summary.skipped as i64)
    .bind(summary.removed as i64)
    .execute(&mut **tx)
    .await
    .context("failed to update scan progress")?;
    Ok(())
}

async fn get_or_create_artist(tx: &mut Transaction<'_, Sqlite>, name: &str) -> Result<i64> {
    sqlx::query("INSERT OR IGNORE INTO artists (name) VALUES (?)")
        .bind(name)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("failed to store Artist {name}"))?;
    sqlx::query_scalar::<_, i64>("SELECT id FROM artists WHERE name = ?")
        .bind(name)
        .fetch_one(&mut **tx)
        .await
        .with_context(|| format!("failed to load Artist {name}"))
}

async fn get_or_create_album(
    tx: &mut Transaction<'_, Sqlite>,
    title: &str,
    album_artist_id: i64,
) -> Result<i64> {
    sqlx::query("INSERT OR IGNORE INTO albums (title, album_artist_id) VALUES (?, ?)")
        .bind(title)
        .bind(album_artist_id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("failed to store Album {title}"))?;
    sqlx::query_scalar::<_, i64>("SELECT id FROM albums WHERE title = ? AND album_artist_id = ?")
        .bind(title)
        .bind(album_artist_id)
        .fetch_one(&mut **tx)
        .await
        .with_context(|| format!("failed to load Album {title}"))
}

fn read_directory(dir: &Path) -> std::io::Result<Vec<DirectoryItem>> {
    Ok(collect_directory_entries(dir, fs::read_dir(dir)?))
}

fn collect_directory_entries(
    dir: &Path,
    entries: impl IntoIterator<Item = std::io::Result<fs::DirEntry>>,
) -> Vec<DirectoryItem> {
    let mut items = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                // Keep entries already collected and quarantine the directory;
                // the failing entry's path is unknown, so this is not proof that
                // any sibling was removed.
                items.push(DirectoryItem::Error(dir.to_path_buf(), error));
                continue;
            }
        };
        let path = entry.path();
        match entry.file_type() {
            Ok(file_type) if file_type.is_dir() => items.push(DirectoryItem::Directory(path)),
            Ok(file_type) if file_type.is_file() && is_supported_audio_path(&path) => {
                items.push(DirectoryItem::AudioFile(path));
            }
            Ok(_) => {}
            Err(error) => items.push(DirectoryItem::Error(path, error)),
        }
    }
    items.sort_by(|left, right| left.path().cmp(right.path()));
    items
}

fn relative_path(root: &Path, path: &Path) -> String {
    let relative = path
        .strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    if relative.is_empty() {
        ".".to_string()
    } else {
        relative
    }
}

fn is_supported_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .map(|extension| {
            SUPPORTED_EXTENSIONS
                .iter()
                .any(|supported| extension.eq_ignore_ascii_case(supported))
        })
        .unwrap_or(false)
}

fn modified_ns(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

pub(crate) fn normalize_component(value: &str) -> String {
    let normalized = value.trim().nfc().collect::<String>();
    let folded = normalized.as_str().case_fold().collect::<String>();
    folded.as_str().nfc().collect()
}

fn push_identity_component(key: &mut String, tag: char, value: &str) {
    let normalized = normalize_component(value);
    key.push(tag);
    key.push_str(&normalized.len().to_string());
    key.push(':');
    key.push_str(&normalized);
    key.push(';');
}

fn make_identity_key(
    title: Option<&str>,
    album: Option<&str>,
    artists: &[String],
) -> (Option<String>, Option<String>) {
    let mut missing = Vec::new();
    if title
        .map(normalize_component)
        .unwrap_or_default()
        .is_empty()
    {
        missing.push("title");
    }
    if album
        .map(normalize_component)
        .unwrap_or_default()
        .is_empty()
    {
        missing.push("album");
    }
    if artists.is_empty()
        || artists
            .iter()
            .any(|artist| normalize_component(artist).is_empty())
    {
        missing.push("artist");
    }
    if !missing.is_empty() {
        return (
            None,
            Some(format!(
                "missing normalized Track identity component(s): {}",
                missing.join(", ")
            )),
        );
    }

    let mut key = String::from("v1|");
    push_identity_component(&mut key, 't', title.unwrap_or_default());
    push_identity_component(&mut key, 'a', album.unwrap_or_default());
    key.push_str(&format!("n{}|", artists.len()));
    for artist in artists {
        push_identity_component(&mut key, 'r', artist);
    }
    (Some(key), None)
}

fn fidelity_rank(path: &Path, properties: &lofty::properties::FileProperties) -> i64 {
    let extension = path
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let lossless = matches!(extension.as_str(), "flac" | "wav" | "aiff" | "aif");
    let bitrate = i64::from(properties.audio_bitrate().unwrap_or(0));
    let sample_rate = i64::from(properties.sample_rate().unwrap_or(0));
    let bit_depth = i64::from(properties.bit_depth().unwrap_or(0));
    let quality = (bit_depth * 1_000_000 + sample_rate * 100 + bitrate).min(999_999_999);
    (if lossless { 1_000_000_000 } else { 0 }) + quality
}

fn extract_metadata(
    path: &Path,
    bytes: &[u8],
    file_type: lofty::file::FileType,
) -> Result<ExtractedMetadata> {
    let tagged_file = lofty::probe::Probe::with_file_type(Cursor::new(bytes), file_type)
        .read()
        .with_context(|| format!("could not read audio tags from {}", path.display()))?;
    let content_sha256 = format!("{:x}", Sha256::digest(bytes));
    let crate::metadata_tags::TagImport {
        observations: identifier_observations,
        complete: identifier_import_complete,
        diagnostics: identifier_diagnostics,
    } = crate::metadata_tags::extract_identifier_observations(bytes, file_type, &tagged_file)?;
    let properties = tagged_file.properties();
    let duration_ms = properties.duration().as_millis() as i64;
    let fidelity_rank = fidelity_rank(path, properties);
    let tag = tagged_file
        .primary_tag()
        .or_else(|| tagged_file.first_tag());

    let fallback_title = path
        .file_stem()
        .and_then(OsStr::to_str)
        .map(str::trim)
        .filter(|stem| !stem.is_empty())
        .unwrap_or(UNKNOWN_TRACK)
        .to_string();

    let Some(tag) = tag else {
        let (identity_key, identity_diagnostic) = make_identity_key(None, None, &[]);
        return Ok(ExtractedMetadata {
            title: fallback_title,
            artists: vec![UNKNOWN_ARTIST.to_string()],
            album: UNKNOWN_ALBUM.to_string(),
            album_artist: None,
            track_number: None,
            disc_number: None,
            year: None,
            genre: None,
            genres: Vec::new(),
            duration_ms,
            identity_key,
            identity_diagnostic,
            fidelity_rank,
            content_sha256,
            identifier_observations,
            identifier_import_complete,
            identifier_diagnostics,
        });
    };

    // Capture raw identity components before applying display fallbacks. A
    // filename or Unknown bucket must never become proof of Track identity.
    let raw_title = tag
        .title()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let raw_album = tag
        .album()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let mut raw_artists = collect_tag_values(tag, &[ItemKey::TrackArtists]);
    if raw_artists.is_empty() {
        raw_artists = collect_tag_values(tag, &[ItemKey::TrackArtist]);
    }
    let (identity_key, identity_diagnostic) =
        make_identity_key(raw_title.as_deref(), raw_album.as_deref(), &raw_artists);

    let title = raw_title.clone().unwrap_or(fallback_title);
    let album = raw_album
        .clone()
        .unwrap_or_else(|| UNKNOWN_ALBUM.to_string());
    let album_artist = collect_tag_values(tag, &[ItemKey::AlbumArtist])
        .into_iter()
        .next()
        .or_else(|| {
            collect_tag_values(tag, &[ItemKey::AlbumArtists])
                .into_iter()
                .next()
        });
    let genres = collect_tag_values(tag, &[ItemKey::Genre]);
    let genre = genres.first().cloned();
    let year = tag.date().map(|date| date.year as i64).or_else(|| {
        tag.get_string(ItemKey::Year)
            .or_else(|| tag.get_string(ItemKey::RecordingDate))
            .and_then(|value| value.trim().get(..4))
            .and_then(|value| value.parse::<i64>().ok())
    });

    Ok(ExtractedMetadata {
        title,
        artists: raw_artists,
        album,
        album_artist,
        track_number: tag.track().map(i64::from),
        disc_number: tag.disk().map(i64::from),
        year,
        genre,
        genres,
        duration_ms,
        identity_key,
        identity_diagnostic,
        fidelity_rank,
        content_sha256,
        identifier_observations,
        identifier_import_complete,
        identifier_diagnostics,
    })
}

fn collect_tag_values(tag: &Tag, keys: &[ItemKey]) -> Vec<String> {
    let mut values = Vec::new();
    for key in keys {
        for raw_value in tag.get_strings(*key) {
            for part in raw_value.split('\0') {
                let trimmed = part.trim();
                if !trimmed.is_empty() && !values.iter().any(|existing| existing == trimmed) {
                    values.push(trimmed.to_string());
                }
            }
        }
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_normalization_is_conservative_and_ordered() {
        assert_eq!(normalize_component("  Björk  "), "björk");
        let artists = vec!["Artist One".to_string(), "Artist Two".to_string()];
        let (left, left_diagnostic) = make_identity_key(Some("Title"), Some("Album"), &artists);
        let (right, right_diagnostic) = make_identity_key(
            Some("  title  "),
            Some("album"),
            &["artist one".to_string(), "ARTIST TWO".to_string()],
        );
        assert_eq!(left, right);
        assert_eq!(left_diagnostic, None);
        assert_eq!(right_diagnostic, None);

        let (reordered, _) = make_identity_key(
            Some("Title"),
            Some("Album"),
            &["Artist Two".to_string(), "Artist One".to_string()],
        );
        assert_ne!(left, reordered);
    }

    #[test]
    fn missing_identity_components_are_not_inferred() {
        let (key, diagnostic) = make_identity_key(None, Some("Album"), &[]);
        assert_eq!(key, None);
        let diagnostic = diagnostic.unwrap();
        assert!(diagnostic.contains("title"));
        assert!(diagnostic.contains("artist"));
    }

    fn write_snapshot_identity(path: &Path, title: &str, recording: &str) {
        use lofty::config::WriteOptions;
        use lofty::file::{AudioFile, TaggedFileExt};
        use lofty::tag::{ItemKey, Tag, TagType};

        let mut tagged = lofty::read_from_path(path).unwrap();
        tagged.clear();
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.insert_text(ItemKey::TrackTitle, title.to_string());
        tag.insert_text(ItemKey::TrackArtist, "Artist".to_string());
        tag.insert_text(ItemKey::AlbumTitle, "Album".to_string());
        tag.insert_text(ItemKey::MusicBrainzRecordingId, recording.to_string());
        tagged.insert_tag(tag);
        tagged.save_to_path(path, WriteOptions::default()).unwrap();
    }

    #[test]
    fn directory_entry_not_found_retains_accumulated_and_later_siblings() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("a.flac");
        let second = temp.path().join("b.flac");
        fs::write(&first, b"first").unwrap();
        fs::write(&second, b"second").unwrap();
        let mut entries = fs::read_dir(temp.path())
            .unwrap()
            .collect::<std::io::Result<Vec<_>>>()
            .unwrap();
        entries.sort_by_key(|entry| entry.path());
        assert_eq!(entries.len(), 2);
        let second_entry = entries.pop().unwrap();
        let first_entry = entries.pop().unwrap();

        let items = collect_directory_entries(
            temp.path(),
            vec![
                Ok(first_entry),
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "injected mid-iteration removal",
                )),
                Ok(second_entry),
            ],
        );
        let audio: Vec<PathBuf> = items
            .iter()
            .filter_map(|item| match item {
                DirectoryItem::AudioFile(path) => Some(path.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(audio, vec![first, second]);
        let errors: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                DirectoryItem::Error(path, error) => Some((path, error)),
                _ => None,
            })
            .collect();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].0.as_path(), temp.path());
        assert_eq!(errors[0].1.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn snapshot_rejects_same_length_write_during_read() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("song.flac");
        fs::write(&path, b"abc").unwrap();
        let changed_path = path.clone();
        let result = read_file_snapshot_with_hook(&path, move || {
            std::thread::sleep(Duration::from_millis(20));
            fs::write(&changed_path, b"xyz").unwrap();
        });
        assert!(
            result.is_err(),
            "same-length interleaving write was accepted"
        );
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("snapshot rejected")
        );
    }

    #[test]
    fn hash_tags_and_size_come_from_one_snapshot_after_path_rewrite() {
        const ORIGINAL_ID: &str = "22222222-2222-4222-8222-222222222222";
        const CHANGED_ID: &str = "99999999-9999-4999-8999-999999999999";
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("song.flac");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/track.flac");
        fs::copy(fixture, &path).unwrap();
        write_snapshot_identity(&path, "Original", ORIGINAL_ID);
        let snapshot = read_file_snapshot(&path).unwrap();
        write_snapshot_identity(&path, "Changed", CHANGED_ID);

        let extracted =
            extract_metadata(&path, &snapshot.bytes, lofty::file::FileType::Flac).unwrap();
        assert_eq!(extracted.title, "Original");
        assert_eq!(
            extracted.content_sha256,
            format!("{:x}", Sha256::digest(&snapshot.bytes))
        );
        assert_eq!(snapshot.file_size, snapshot.bytes.len() as i64);
        assert!(
            extracted
                .identifier_observations
                .iter()
                .any(|observation| observation.value == ORIGINAL_ID)
        );
        assert!(
            !extracted
                .identifier_observations
                .iter()
                .any(|observation| observation.value == CHANGED_ID)
        );
        let current_hash = format!("{:x}", Sha256::digest(fs::read(&path).unwrap()));
        assert_ne!(current_hash, extracted.content_sha256);
    }
}
