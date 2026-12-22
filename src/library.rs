use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result};
use lofty::prelude::*;
use lofty::tag::{ItemKey, Tag};
use sqlx::{Sqlite, SqlitePool, Transaction};

pub const UNKNOWN_ARTIST: &str = "Unknown Artist";
pub const UNKNOWN_ALBUM: &str = "Unknown Album";

const SUPPORTED_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "aac", "m4a", "ogg", "oga", "opus", "wav", "aiff", "aif",
];

#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub batch_size: usize,
    pub batch_delay: Duration,
}

pub struct ScanCoordinator {
    running: AtomicBool,
}

impl ScanCoordinator {
    pub fn new(running: bool) -> Self {
        Self {
            running: AtomicBool::new(running),
        }
    }

    pub fn try_start(&self) -> bool {
        self.running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub fn finish(&self) {
        self.running.store(false, Ordering::SeqCst);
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
    duration_ms: i64,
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

struct PendingTrack {
    relative_path: String,
    file_size: i64,
    modified_ns: i64,
    extracted: ExtractedMetadata,
    existing_track_id: Option<i64>,
}

#[derive(Default)]
struct PendingBatch {
    tracks: Vec<PendingTrack>,
    errors: Vec<(String, String)>,
}

enum DirectoryItem {
    Directory(PathBuf),
    AudioFile(PathBuf),
    Error(PathBuf, String),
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
    let mut tx = pool
        .begin()
        .await
        .context("failed to start scan status transaction")?;

    sqlx::query("DELETE FROM scan_errors")
        .execute(&mut *tx)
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
    .execute(&mut *tx)
    .await
    .context("failed to mark scan as scanning")?;

    tx.commit()
        .await
        .context("failed to commit scan status transaction")?;

    Ok(())
}

pub async fn run_scan(pool: SqlitePool, music_dir: PathBuf, options: ScanOptions) {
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
        }
        Err(error) => {
            tracing::error!(%error, "Library scan failed");
            if let Err(status_error) = mark_failed(&pool, &format!("{error:#}")).await {
                tracing::error!(
                    error = %status_error,
                    "failed to record failed Library scan status"
                );
            }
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

    while let Some(dir) = pending_dirs.pop() {
        let dir_for_task = dir.clone();
        let items_result = tokio::task::spawn_blocking(move || read_directory(&dir_for_task))
            .await
            .context("directory walker task failed")?;

        let items = match items_result {
            Ok(items) => items,
            Err(error) => {
                batch
                    .errors
                    .push((relative_path(music_dir, &dir), error.to_string()));
                processed_since_flush += 1;
                if processed_since_flush >= options.batch_size {
                    flush_batch(pool, &mut summary, &mut batch).await?;
                    processed_since_flush = 0;
                    pause_for_tests(options.batch_delay).await;
                }
                continue;
            }
        };

        let mut subdirectories = Vec::new();
        for item in items {
            match item {
                DirectoryItem::Directory(path) => {
                    subdirectories.push(path);
                }
                DirectoryItem::Error(path, message) => {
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
                flush_batch(pool, &mut summary, &mut batch).await?;
                processed_since_flush = 0;
                pause_for_tests(options.batch_delay).await;
            }
        }

        for subdirectory in subdirectories.into_iter().rev() {
            pending_dirs.push(subdirectory);
        }
    }

    if processed_since_flush > 0 || !batch.tracks.is_empty() || !batch.errors.is_empty() {
        flush_batch(pool, &mut summary, &mut batch).await?;
        pause_for_tests(options.batch_delay).await;
    }

    finish_scan(pool, &mut summary, &seen_paths).await?;

    Ok(summary)
}

async fn pause_for_tests(delay: Duration) {
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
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

    let path_for_metadata = path.to_path_buf();
    let metadata = match tokio::task::spawn_blocking(move || fs::metadata(&path_for_metadata))
        .await
        .context("file metadata task failed")?
    {
        Ok(metadata) => metadata,
        Err(error) => {
            summary.skipped += 1;
            batch.errors.push((relative, error.to_string()));
            return Ok(());
        }
    };

    let file_size = metadata.len() as i64;
    let modified_ns = modified_ns(&metadata);

    let existing = sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT id, file_size, modified_ns FROM tracks WHERE path = ?",
    )
    .bind(&relative)
    .fetch_optional(pool)
    .await
    .with_context(|| format!("failed to look up Track {relative}"))?;

    if let Some((_, existing_size, existing_modified)) = existing {
        if existing_size == file_size && existing_modified == modified_ns {
            summary.unchanged += 1;
            seen_paths.insert(relative);
            return Ok(());
        }
    }

    let path_for_extraction = path.to_path_buf();
    let extracted =
        match tokio::task::spawn_blocking(move || extract_metadata(&path_for_extraction))
            .await
            .context("metadata extraction task failed")?
        {
            Ok(extracted) => extracted,
            Err(error) => {
                summary.skipped += 1;
                batch.errors.push((relative, format!("{error:#}")));
                return Ok(());
            }
        };

    seen_paths.insert(relative.clone());
    batch.tracks.push(PendingTrack {
        relative_path: relative,
        file_size,
        modified_ns,
        extracted,
        existing_track_id: existing.map(|(id, _, _)| id),
    });

    Ok(())
}

async fn flush_batch(
    pool: &SqlitePool,
    summary: &mut ScanSummary,
    batch: &mut PendingBatch,
) -> Result<()> {
    let mut tx = pool
        .begin()
        .await
        .context("failed to start scan batch transaction")?;

    for pending in batch.tracks.drain(..) {
        persist_track(
            &mut tx,
            &pending.relative_path,
            pending.file_size,
            pending.modified_ns,
            &pending.extracted,
            pending.existing_track_id,
            summary,
        )
        .await?;
    }

    for (path, message) in batch.errors.drain(..) {
        sqlx::query("INSERT INTO scan_errors (path, message) VALUES (?, ?)")
            .bind(path)
            .bind(message)
            .execute(&mut *tx)
            .await
            .context("failed to record scan error")?;
    }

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
    .execute(&mut *tx)
    .await
    .context("failed to update scan progress")?;

    tx.commit()
        .await
        .context("failed to commit scan batch transaction")?;

    Ok(())
}

async fn finish_scan(
    pool: &SqlitePool,
    summary: &mut ScanSummary,
    seen_paths: &HashSet<String>,
) -> Result<()> {
    let mut tx = pool
        .begin()
        .await
        .context("failed to start scan finalization transaction")?;

    let stored_paths: Vec<(i64, String)> = sqlx::query_as("SELECT id, path FROM tracks")
        .fetch_all(&mut *tx)
        .await
        .context("failed to list stored Tracks")?;

    for (track_id, stored_path) in stored_paths {
        if !seen_paths.contains(&stored_path) {
            sqlx::query("DELETE FROM tracks WHERE id = ?")
                .bind(track_id)
                .execute(&mut *tx)
                .await
                .with_context(|| format!("failed to remove Track {stored_path}"))?;
            summary.removed += 1;
        }
    }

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
           discovered = ?, \
           added = ?, \
           updated = ?, \
           unchanged = ?, \
           skipped = ?, \
           removed = ?, \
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

async fn persist_track(
    tx: &mut Transaction<'_, Sqlite>,
    relative_path: &str,
    file_size: i64,
    modified_ns: i64,
    extracted: &ExtractedMetadata,
    existing_track_id: Option<i64>,
    summary: &mut ScanSummary,
) -> Result<()> {
    let artists = if extracted.artists.is_empty() {
        vec![UNKNOWN_ARTIST.to_string()]
    } else {
        extracted.artists.clone()
    };

    let album_artist_name = extracted
        .album_artist
        .clone()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| artists[0].clone());

    let album_title = if extracted.album.trim().is_empty() {
        UNKNOWN_ALBUM.to_string()
    } else {
        extracted.album.trim().to_string()
    };

    let album_artist_id = get_or_create_artist(tx, &album_artist_name).await?;
    let album_id = get_or_create_album(tx, &album_title, album_artist_id).await?;

    let track_id = if let Some(track_id) = existing_track_id {
        sqlx::query(
            "UPDATE tracks SET \
               file_size = ?, modified_ns = ?, title = ?, album_id = ?, disc_number = ?, \
               track_number = ?, year = ?, genre = ?, duration_ms = ?, \
               updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ?",
        )
        .bind(file_size)
        .bind(modified_ns)
        .bind(&extracted.title)
        .bind(album_id)
        .bind(extracted.disc_number)
        .bind(extracted.track_number)
        .bind(extracted.year)
        .bind(&extracted.genre)
        .bind(extracted.duration_ms)
        .bind(track_id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("failed to update Track {relative_path}"))?;

        sqlx::query("DELETE FROM track_artists WHERE track_id = ?")
            .bind(track_id)
            .execute(&mut **tx)
            .await
            .context("failed to replace Track artist credits")?;

        summary.updated += 1;
        track_id
    } else {
        let result = sqlx::query(
            "INSERT INTO tracks \
             (path, file_size, modified_ns, title, album_id, disc_number, track_number, \
              year, genre, duration_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(relative_path)
        .bind(file_size)
        .bind(modified_ns)
        .bind(&extracted.title)
        .bind(album_id)
        .bind(extracted.disc_number)
        .bind(extracted.track_number)
        .bind(extracted.year)
        .bind(&extracted.genre)
        .bind(extracted.duration_ms)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("failed to insert Track {relative_path}"))?;

        summary.added += 1;
        result.last_insert_rowid()
    };

    for (position, artist_name) in artists.iter().enumerate() {
        let artist_id = get_or_create_artist(tx, artist_name).await?;
        sqlx::query(
            "INSERT OR IGNORE INTO track_artists (track_id, artist_id, position) \
             VALUES (?, ?, ?)",
        )
        .bind(track_id)
        .bind(artist_id)
        .bind(position as i64)
        .execute(&mut **tx)
        .await
        .context("failed to store Track artist credit")?;
    }

    Ok(())
}

async fn get_or_create_artist(tx: &mut Transaction<'_, Sqlite>, name: &str) -> Result<i64> {
    sqlx::query("INSERT OR IGNORE INTO artists (name) VALUES (?)")
        .bind(name)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("failed to store Artist {name}"))?;

    let id = sqlx::query_scalar::<_, i64>("SELECT id FROM artists WHERE name = ?")
        .bind(name)
        .fetch_one(&mut **tx)
        .await
        .with_context(|| format!("failed to load Artist {name}"))?;

    Ok(id)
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

    let id = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM albums WHERE title = ? AND album_artist_id = ?",
    )
    .bind(title)
    .bind(album_artist_id)
    .fetch_one(&mut **tx)
    .await
    .with_context(|| format!("failed to load Album {title}"))?;

    Ok(id)
}

fn read_directory(dir: &Path) -> std::io::Result<Vec<DirectoryItem>> {
    let mut items = Vec::new();
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        match entry.file_type() {
            Ok(file_type) if file_type.is_dir() => items.push(DirectoryItem::Directory(path)),
            Ok(file_type) if file_type.is_file() && is_supported_audio_path(&path) => {
                items.push(DirectoryItem::AudioFile(path));
            }
            Ok(_) => {}
            Err(error) => items.push(DirectoryItem::Error(path, error.to_string())),
        }
    }

    items.sort_by(|left, right| left.path().cmp(right.path()));
    Ok(items)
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

fn extract_metadata(path: &Path) -> Result<ExtractedMetadata> {
    let tagged_file = lofty::read_from_path(path)
        .with_context(|| format!("could not read audio tags from {}", path.display()))?;

    let tag = tagged_file
        .primary_tag()
        .or_else(|| tagged_file.first_tag());

    let duration_ms = tagged_file.properties().duration().as_millis() as i64;

    let fallback_title = path
        .file_stem()
        .and_then(OsStr::to_str)
        .map(str::trim)
        .filter(|stem| !stem.is_empty())
        .unwrap_or("Unknown Track")
        .to_string();

    let Some(tag) = tag else {
        return Ok(ExtractedMetadata {
            title: fallback_title,
            artists: vec![UNKNOWN_ARTIST.to_string()],
            album: UNKNOWN_ALBUM.to_string(),
            album_artist: None,
            track_number: None,
            disc_number: None,
            year: None,
            genre: None,
            duration_ms,
        });
    };

    let title = tag
        .title()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback_title);

    let mut artists = collect_tag_values(tag, &[ItemKey::TrackArtists]);
    if artists.is_empty() {
        artists = collect_tag_values(tag, &[ItemKey::TrackArtist]);
    }

    let album_artist = collect_tag_values(tag, &[ItemKey::AlbumArtist])
        .into_iter()
        .next()
        .or_else(|| {
            collect_tag_values(tag, &[ItemKey::AlbumArtists])
                .into_iter()
                .next()
        });

    let album = tag
        .album()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| UNKNOWN_ALBUM.to_string());

    let genre = collect_tag_values(tag, &[ItemKey::Genre])
        .into_iter()
        .next();

    let year = tag.date().map(|date| date.year as i64).or_else(|| {
        tag.get_string(ItemKey::Year)
            .or_else(|| tag.get_string(ItemKey::RecordingDate))
            .and_then(|value| value.trim().get(..4))
            .and_then(|value| value.parse::<i64>().ok())
    });

    Ok(ExtractedMetadata {
        title,
        artists,
        album,
        album_artist,
        track_number: tag.track().map(i64::from),
        disc_number: tag.disk().map(i64::from),
        year,
        genre,
        duration_ms,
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
