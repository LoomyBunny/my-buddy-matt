use anyhow::{Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqlitePool};

const GENERATION_BATCH_SIZE: i64 = 512;

#[derive(Debug, Serialize, FromRow)]
struct GenerationTrackRow {
    id: i64,
    preferred_media_file_id: Option<i64>,
    normalized_identity_key: Option<String>,
    title: String,
    album_id: i64,
    album_title: String,
    album_artist_id: i64,
    album_artist_name: String,
    disc_number: Option<i64>,
    track_number: Option<i64>,
    year: Option<i64>,
    genre: Option<String>,
    duration_ms: i64,
    preferred_path: Option<String>,
    preferred_file_size: Option<i64>,
    preferred_modified_ns: Option<i64>,
    preferred_content_sha256: Option<String>,
    preferred_updated_at: Option<String>,
}

fn hash_row(hasher: &mut Sha256, section: &str, row: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(row)?;
    hasher.update(section.as_bytes());
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
    Ok(())
}

pub(super) async fn library_generation(pool: &SqlitePool) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"my-buddy-matt/scanner-generation/v2\0");

    let mut track_cursor = 0i64;
    loop {
        let batch = sqlx::query_as::<_, GenerationTrackRow>(
            "SELECT t.id, t.preferred_media_file_id, t.normalized_identity_key, t.title, \
                    t.album_id, a.title AS album_title, \
                    album_artist.id AS album_artist_id, \
                    album_artist.name AS album_artist_name, \
                    t.disc_number, t.track_number, t.year, t.genre, t.duration_ms, \
                    preferred.path AS preferred_path, \
                    preferred.file_size AS preferred_file_size, \
                    preferred.modified_ns AS preferred_modified_ns, \
                    preferred.content_sha256 AS preferred_content_sha256, \
                    preferred.updated_at AS preferred_updated_at \
             FROM tracks t \
             JOIN albums a ON a.id = t.album_id \
             JOIN artists album_artist ON album_artist.id = a.album_artist_id \
             LEFT JOIN media_files preferred \
               ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id \
             WHERE t.id > ? ORDER BY t.id LIMIT ?",
        )
        .bind(track_cursor)
        .bind(GENERATION_BATCH_SIZE)
        .fetch_all(pool)
        .await
        .context("failed to load Track generation batch")?;
        if batch.is_empty() {
            break;
        }
        for row in &batch {
            hash_row(&mut hasher, "tracks", row)?;
        }
        track_cursor = batch.last().expect("nonempty batch").id;
    }

    let mut artist_cursor = (0i64, 0i64, 0i64);
    loop {
        let batch = sqlx::query_as::<_, (i64, i64, String, i64)>(
            "SELECT ta.track_id, ta.artist_id, ar.name, ta.position \
             FROM track_artists ta JOIN artists ar ON ar.id = ta.artist_id \
             WHERE (ta.track_id, ta.position, ta.artist_id) > (?, ?, ?) \
             ORDER BY ta.track_id, ta.position, ta.artist_id LIMIT ?",
        )
        .bind(artist_cursor.0)
        .bind(artist_cursor.1)
        .bind(artist_cursor.2)
        .bind(GENERATION_BATCH_SIZE)
        .fetch_all(pool)
        .await
        .context("failed to load Track Artist generation batch")?;
        if batch.is_empty() {
            break;
        }
        for row in &batch {
            hash_row(&mut hasher, "artists", row)?;
        }
        let last = batch.last().expect("nonempty batch");
        artist_cursor = (last.0, last.3, last.1);
    }

    let mut genre_cursor = (0i64, String::new(), String::new());
    loop {
        let batch = sqlx::query_as::<_, (i64, String, String)>(
            "SELECT track_id, normalized_value, source FROM track_genres \
             WHERE (track_id, normalized_value, source) > (?, ?, ?) \
             ORDER BY track_id, normalized_value, source LIMIT ?",
        )
        .bind(genre_cursor.0)
        .bind(&genre_cursor.1)
        .bind(&genre_cursor.2)
        .bind(GENERATION_BATCH_SIZE)
        .fetch_all(pool)
        .await
        .context("failed to load Track genre generation batch")?;
        if batch.is_empty() {
            break;
        }
        for row in &batch {
            hash_row(&mut hasher, "genres", row)?;
        }
        let last = batch.last().expect("nonempty batch");
        genre_cursor = (last.0, last.1.clone(), last.2.clone());
    }

    Ok(format!("{:x}", hasher.finalize()))
}
