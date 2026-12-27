use std::collections::BTreeMap;
use std::fmt::{Display, Formatter};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, Sqlite, SqlitePool, Transaction};

use crate::db::HOST_ROLE;
use crate::mixes::{self, MixWeights, PlayableTrack};

pub const RANKER_VERSION: &str = "local-up-next-v1";
const RUN_COLUMNS: &str = "id, user_id, scanner_generation, ranker_version, \
     input_fingerprint, input_revision, ranking_date, weights_fingerprint, \
     candidate_limit, batch_size, status, total_tracks, completed_tracks, \
     reused_tracks, last_track_id, failure_message";

#[derive(Clone, Debug)]
pub struct UpNextOptions {
    pub batch_size: usize,
    pub candidate_limit: usize,
    pub batch_delay: Duration,
    pub test_gate_dir: Option<PathBuf>,
}

impl Default for UpNextOptions {
    fn default() -> Self {
        Self {
            batch_size: 8,
            candidate_limit: 25,
            batch_delay: Duration::ZERO,
            test_gate_dir: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct UpNextProvenance {
    pub scanner_generation: String,
    pub ranker_version: String,
    pub ranking_date: String,
    pub input_fingerprint: String,
    pub input_revision: i64,
    pub prepared_at: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct UpNextStatus {
    pub state: String,
    pub scanner_generation: Option<String>,
    pub ranker_version: Option<String>,
    pub ranking_date: Option<String>,
    pub input_revision: i64,
    pub total_tracks: i64,
    pub completed_tracks: i64,
    pub reused_tracks: i64,
    pub candidate_limit: i64,
    pub batch_size: i64,
    pub failure_message: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PreparedUpNext {
    pub status: String,
    pub anchor_track_id: i64,
    pub candidates: Vec<PlayableTrack>,
    pub provenance: Option<UpNextProvenance>,
    pub current_provenance: Option<UpNextProvenance>,
}

#[derive(Debug, FromRow)]
struct StateRow {
    current_run_id: Option<i64>,
    scan_state: String,
    input_revision: i64,
    failure_message: Option<String>,
}

#[derive(Clone, Debug, FromRow)]
struct RunRow {
    id: i64,
    user_id: i64,
    scanner_generation: String,
    ranker_version: String,
    input_fingerprint: String,
    input_revision: i64,
    ranking_date: String,
    weights_fingerprint: String,
    candidate_limit: i64,
    batch_size: i64,
    status: String,
    total_tracks: i64,
    completed_tracks: i64,
    reused_tracks: i64,
    last_track_id: i64,
    failure_message: Option<String>,
}

#[derive(Debug, FromRow)]
struct ListRow {
    run_id: i64,
    status: String,
    prepared_at: String,
}

#[derive(Debug, FromRow)]
struct TrackAvailability {
    id: i64,
    available: i64,
}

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

#[derive(Debug)]
struct PendingList {
    track_id: i64,
    status: &'static str,
    candidates: Vec<mixes::MixTrack>,
}

#[derive(Debug)]
struct Superseded;

impl Display for Superseded {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Up Next run was superseded")
    }
}

impl std::error::Error for Superseded {}

async fn load_state(pool: &SqlitePool) -> Result<StateRow> {
    sqlx::query_as::<_, StateRow>(
        "SELECT current_run_id, scan_state, input_revision, failure_message \
         FROM up_next_state WHERE id = 1",
    )
    .fetch_one(pool)
    .await
    .context("failed to load Up Next state")
}

async fn load_state_tx(tx: &mut Transaction<'_, Sqlite>) -> Result<StateRow> {
    sqlx::query_as::<_, StateRow>(
        "SELECT current_run_id, scan_state, input_revision, failure_message \
         FROM up_next_state WHERE id = 1",
    )
    .fetch_one(&mut **tx)
    .await
    .context("failed to load Up Next state")
}

async fn load_run(pool: &SqlitePool, run_id: i64) -> Result<Option<RunRow>> {
    let sql = format!("SELECT {RUN_COLUMNS} FROM up_next_runs WHERE id = ?");
    sqlx::query_as::<_, RunRow>(&sql)
        .bind(run_id)
        .fetch_optional(pool)
        .await
        .context("failed to load Up Next run")
}

fn provenance(run: &RunRow, prepared_at: Option<String>) -> UpNextProvenance {
    UpNextProvenance {
        scanner_generation: run.scanner_generation.clone(),
        ranker_version: run.ranker_version.clone(),
        ranking_date: run.ranking_date.clone(),
        input_fingerprint: run.input_fingerprint.clone(),
        input_revision: run.input_revision,
        prepared_at,
    }
}

fn fingerprint(value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value).context("failed to serialize Up Next fingerprint")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn weights_fingerprint(weights: &MixWeights) -> Result<String> {
    fingerprint(weights)
}

fn run_is_current(
    state: &StateRow,
    run: &RunRow,
    user_id: i64,
    weights_hash: &str,
    ranking_date: &str,
) -> bool {
    state.current_run_id == Some(run.id)
        && state.scan_state == "idle"
        && state.input_revision == run.input_revision
        && run.user_id == user_id
        && run.weights_fingerprint == weights_hash
        && run.ranking_date == ranking_date
}

pub async fn status(pool: &SqlitePool, user_id: i64, weights: &MixWeights) -> Result<UpNextStatus> {
    let state = load_state(pool).await?;
    let run = match state.current_run_id {
        Some(run_id) => load_run(pool, run_id).await?,
        None => None,
    };
    let weights_hash = weights_fingerprint(weights)?;
    let ranking_date = Utc::now().date_naive().to_string();
    let current = run
        .as_ref()
        .is_some_and(|run| run_is_current(&state, run, user_id, &weights_hash, &ranking_date));
    let state_name = if state.scan_state != "idle" {
        state.scan_state.clone()
    } else if let Some(run) = run.as_ref()
        && run.user_id == user_id
        && !current
    {
        "stale".to_string()
    } else {
        run.as_ref()
            .map(|run| run.status.clone())
            .unwrap_or_else(|| "pending".to_string())
    };

    Ok(UpNextStatus {
        state: state_name,
        scanner_generation: run.as_ref().map(|run| run.scanner_generation.clone()),
        ranker_version: run.as_ref().map(|run| run.ranker_version.clone()),
        ranking_date: run.as_ref().map(|run| run.ranking_date.clone()),
        input_revision: state.input_revision,
        total_tracks: run.as_ref().map_or(0, |run| run.total_tracks),
        completed_tracks: run.as_ref().map_or(0, |run| run.completed_tracks),
        reused_tracks: run.as_ref().map_or(0, |run| run.reused_tracks),
        candidate_limit: run.as_ref().map_or(0, |run| run.candidate_limit),
        batch_size: run.as_ref().map_or(0, |run| run.batch_size),
        failure_message: state
            .failure_message
            .or_else(|| run.as_ref().and_then(|run| run.failure_message.clone())),
    })
}

pub async fn get_prepared_up_next(
    pool: &SqlitePool,
    user_id: i64,
    anchor_track_id: i64,
    weights: &MixWeights,
) -> Result<Option<PreparedUpNext>> {
    let exists = sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM tracks WHERE id = ?)")
        .bind(anchor_track_id)
        .fetch_one(pool)
        .await
        .context("failed to check Up Next anchor Track")?;
    if exists != 1 {
        return Ok(None);
    }

    let state = load_state(pool).await?;
    let current_run = match state.current_run_id {
        Some(run_id) => load_run(pool, run_id).await?,
        None => None,
    };
    let list = sqlx::query_as::<_, ListRow>(
        "SELECT run_id, status, prepared_at FROM up_next_lists \
         WHERE user_id = ? AND track_id = ?",
    )
    .bind(user_id)
    .bind(anchor_track_id)
    .fetch_optional(pool)
    .await
    .context("failed to load prepared Up Next list")?;
    let list_run = match list.as_ref() {
        Some(list) => load_run(pool, list.run_id).await?,
        None => None,
    };
    let weights_hash = weights_fingerprint(weights)?;
    let ranking_date = Utc::now().date_naive().to_string();
    let current_valid = current_run
        .as_ref()
        .is_some_and(|run| run_is_current(&state, run, user_id, &weights_hash, &ranking_date));
    let list_is_current = current_valid
        && list.as_ref().is_some_and(|list| {
            current_run
                .as_ref()
                .is_some_and(|run| run.id == list.run_id)
        });

    let status = if list_is_current {
        list.as_ref()
            .map(|list| list.status.clone())
            .unwrap_or_else(|| "pending".to_string())
    } else if list.is_some() || (current_run.is_some() && state.scan_state != "idle") {
        "stale".to_string()
    } else {
        "pending".to_string()
    };
    let candidates = if status == "ready" {
        load_candidates(pool, user_id, anchor_track_id).await?
    } else {
        Vec::new()
    };

    Ok(Some(PreparedUpNext {
        status,
        anchor_track_id,
        candidates,
        provenance: match (list.as_ref(), list_run.as_ref()) {
            (Some(list), Some(run)) => Some(provenance(run, Some(list.prepared_at.clone()))),
            _ => None,
        },
        current_provenance: current_run.as_ref().map(|run| {
            let mut current = provenance(run, None);
            current.input_revision = state.input_revision;
            current
        }),
    }))
}

#[derive(Debug, FromRow)]
struct CandidateRow {
    position: i64,
    candidate_track_id: i64,
    score: f64,
    title: String,
    album_id: i64,
    album_title: String,
    album_artist_name: String,
    duration_ms: i64,
    artist_name: Option<String>,
}

struct CandidateBuilder {
    track_id: i64,
    score: f64,
    title: String,
    album_id: i64,
    album_title: String,
    album_artist_name: String,
    duration_ms: i64,
    artist_names: Vec<String>,
}

async fn load_candidates(
    pool: &SqlitePool,
    user_id: i64,
    anchor_track_id: i64,
) -> Result<Vec<PlayableTrack>> {
    let rows = sqlx::query_as::<_, CandidateRow>(
        "SELECT c.position, c.candidate_track_id, c.score, t.title, t.album_id, \
                a.title AS album_title, album_artist.name AS album_artist_name, \
                t.duration_ms, artist.name AS artist_name \
         FROM up_next_candidates c \
         JOIN tracks t ON t.id = c.candidate_track_id \
         JOIN media_files preferred \
           ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id \
         JOIN albums a ON a.id = t.album_id \
         JOIN artists album_artist ON album_artist.id = a.album_artist_id \
         LEFT JOIN track_artists ta ON ta.track_id = t.id \
         LEFT JOIN artists artist ON artist.id = ta.artist_id \
         WHERE c.user_id = ? AND c.anchor_track_id = ? \
         ORDER BY c.position, ta.position, artist.name",
    )
    .bind(user_id)
    .bind(anchor_track_id)
    .fetch_all(pool)
    .await
    .context("failed to read prepared Up Next candidates")?;

    let mut builders = BTreeMap::<i64, CandidateBuilder>::new();
    for row in rows {
        let builder = builders
            .entry(row.position)
            .or_insert_with(|| CandidateBuilder {
                track_id: row.candidate_track_id,
                score: row.score,
                title: row.title,
                album_id: row.album_id,
                album_title: row.album_title,
                album_artist_name: row.album_artist_name,
                duration_ms: row.duration_ms,
                artist_names: Vec::new(),
            });
        if let Some(artist_name) = row.artist_name {
            builder.artist_names.push(artist_name);
        }
    }

    Ok(builders
        .into_values()
        .map(|builder| {
            let artist_names = if builder.artist_names.is_empty() {
                builder.album_artist_name
            } else {
                builder.artist_names.join(", ")
            };
            let album_placeholder_svg =
                crate::placeholder::Placeholder::from_name(&builder.album_title).svg();
            PlayableTrack {
                id: builder.track_id,
                title: builder.title,
                artist_names,
                album_id: builder.album_id,
                album_title: builder.album_title,
                duration_ms: builder.duration_ms,
                url: format!("/tracks/{}", builder.track_id),
                audio_url: format!("/tracks/{}/audio", builder.track_id),
                album_placeholder_svg,
                score: builder.score,
                score_display: format!("{:.3}", builder.score),
            }
        })
        .collect())
}

pub async fn mark_scan_started(pool: &SqlitePool) -> Result<()> {
    sqlx::query(
        "UPDATE up_next_state SET scan_state = 'scanning', failure_message = NULL WHERE id = 1",
    )
    .execute(pool)
    .await
    .context("failed to mark Up Next data as scanning")?;
    Ok(())
}

pub async fn mark_scan_failed(pool: &SqlitePool, message: &str) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE up_next_state SET scan_state = 'failed', failure_message = ? WHERE id = 1")
        .bind(message)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE up_next_runs SET status = 'failed', failure_message = ?, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
         WHERE id = (SELECT current_run_id FROM up_next_state WHERE id = 1) \
           AND status = 'processing'",
    )
    .bind(message)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn invalidate_ranking_inputs_tx(tx: &mut Transaction<'_, Sqlite>) -> Result<()> {
    sqlx::query("UPDATE up_next_state SET input_revision = input_revision + 1 WHERE id = 1")
        .execute(&mut **tx)
        .await
        .context("failed to invalidate prepared Up Next ranking inputs")?;
    Ok(())
}

async fn library_generation(pool: &SqlitePool) -> Result<String> {
    let tracks = sqlx::query_as::<_, GenerationTrackRow>(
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
         ORDER BY t.id",
    )
    .fetch_all(pool)
    .await
    .context("failed to load Tracks for scanner generation")?;
    let artists = sqlx::query_as::<_, (i64, i64, String, i64)>(
        "SELECT ta.track_id, ta.artist_id, ar.name, ta.position \
         FROM track_artists ta JOIN artists ar ON ar.id = ta.artist_id \
         ORDER BY ta.track_id, ta.position, ta.artist_id",
    )
    .fetch_all(pool)
    .await
    .context("failed to load Track Artists for scanner generation")?;
    let genres = sqlx::query_as::<_, (i64, String, String)>(
        "SELECT track_id, normalized_value, source FROM track_genres \
         ORDER BY track_id, normalized_value, source",
    )
    .fetch_all(pool)
    .await
    .context("failed to load Track genres for scanner generation")?;

    let mut hasher = Sha256::new();
    hasher.update(b"my-buddy-matt/scanner-generation/v1\0");
    for (section, bytes) in [
        ("tracks", serde_json::to_vec(&tracks)?),
        ("artists", serde_json::to_vec(&artists)?),
        ("genres", serde_json::to_vec(&genres)?),
    ] {
        hasher.update(section.as_bytes());
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(bytes);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[allow(clippy::too_many_arguments)]
async fn prepare_run(
    pool: &SqlitePool,
    user_id: i64,
    scanner_generation: &str,
    input_fingerprint: &str,
    input_revision: i64,
    ranking_date: &str,
    weights_hash: &str,
    options: &UpNextOptions,
) -> Result<(i64, bool)> {
    let mut tx = pool.begin().await?;
    let select = format!(
        "SELECT {RUN_COLUMNS} FROM up_next_runs \
         WHERE user_id = ? AND scanner_generation = ? AND ranker_version = ? \
           AND input_fingerprint = ? AND input_revision = ? AND candidate_limit = ?"
    );
    let existing = sqlx::query_as::<_, RunRow>(&select)
        .bind(user_id)
        .bind(scanner_generation)
        .bind(RANKER_VERSION)
        .bind(input_fingerprint)
        .bind(input_revision)
        .bind(options.candidate_limit as i64)
        .fetch_optional(&mut *tx)
        .await?;

    let (run_id, already_completed) = if let Some(run) = existing {
        if run.status == "completed" {
            sqlx::query("UPDATE up_next_runs SET reused_tracks = total_tracks WHERE id = ?")
                .bind(run.id)
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query(
                "UPDATE up_next_runs SET status = 'processing', batch_size = ?, \
                 failure_message = NULL, finished_at = NULL, \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
            )
            .bind(options.batch_size as i64)
            .bind(run.id)
            .execute(&mut *tx)
            .await?;
        }
        (run.id, run.status == "completed")
    } else {
        let total_tracks = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM tracks")
            .fetch_one(&mut *tx)
            .await?;
        let run_id = sqlx::query(
            "INSERT INTO up_next_runs (\
                user_id, scanner_generation, ranker_version, input_fingerprint, \
                input_revision, ranking_date, weights_fingerprint, candidate_limit, \
                batch_size, status, total_tracks\
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'processing', ?)",
        )
        .bind(user_id)
        .bind(scanner_generation)
        .bind(RANKER_VERSION)
        .bind(input_fingerprint)
        .bind(input_revision)
        .bind(ranking_date)
        .bind(weights_hash)
        .bind(options.candidate_limit as i64)
        .bind(options.batch_size as i64)
        .bind(total_tracks)
        .execute(&mut *tx)
        .await?
        .last_insert_rowid();
        (run_id, false)
    };

    sqlx::query(
        "UPDATE up_next_state SET current_run_id = ?, scan_state = 'idle', \
         failure_message = NULL WHERE id = 1",
    )
    .bind(run_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((run_id, already_completed))
}

async fn run_is_processable(tx: &mut Transaction<'_, Sqlite>, run: &RunRow) -> Result<bool> {
    let state = load_state_tx(tx).await?;
    Ok(state.current_run_id == Some(run.id)
        && state.scan_state == "idle"
        && state.input_revision == run.input_revision)
}

async fn wait_for_test_gate(options: &UpNextOptions, index: usize) -> Result<()> {
    let Some(dir) = &options.test_gate_dir else {
        return Ok(());
    };
    std::fs::create_dir_all(dir).with_context(|| {
        format!(
            "failed to create Up Next test gate directory {}",
            dir.display()
        )
    })?;
    let waiting = dir.join(format!("waiting-{index}"));
    let release = dir.join(format!("release-{index}"));
    std::fs::write(&waiting, b"waiting").with_context(|| {
        format!(
            "failed to write Up Next test gate marker {}",
            waiting.display()
        )
    })?;
    while !release.exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

async fn process_run(
    pool: &SqlitePool,
    run_id: i64,
    weights: &MixWeights,
    options: &UpNextOptions,
) -> Result<()> {
    let run = load_run(pool, run_id)
        .await?
        .ok_or_else(|| anyhow!("Up Next run {run_id} disappeared"))?;
    let snapshot = mixes::local_ranking_snapshot(pool, run.user_id, weights)
        .await
        .map_err(|error| anyhow!(error.to_string()))?;
    if snapshot.ranking_date != run.ranking_date {
        return Err(anyhow!(Superseded));
    }
    let max_track_id = sqlx::query_scalar::<_, i64>("SELECT COALESCE(MAX(id), 0) FROM tracks")
        .fetch_one(pool)
        .await?;
    let mut gate_index = 0usize;

    loop {
        let run = load_run(pool, run_id)
            .await?
            .ok_or_else(|| anyhow!("Up Next run {run_id} disappeared"))?;
        if run.status == "completed" {
            return Ok(());
        }
        let batch = sqlx::query_as::<_, TrackAvailability>(
            "SELECT id, CASE WHEN preferred_media_file_id IS NOT NULL THEN 1 ELSE 0 END AS available \
             FROM tracks WHERE id > ? ORDER BY id LIMIT ?",
        )
        .bind(run.last_track_id)
        .bind(options.batch_size as i64)
        .fetch_all(pool)
        .await
        .context("failed to load Up Next anchor batch")?;
        if batch.is_empty() {
            sqlx::query(
                "UPDATE up_next_runs SET status = 'completed', \
                 finished_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
            )
            .bind(run_id)
            .execute(pool)
            .await?;
            return Ok(());
        }
        let final_batch = batch.last().is_some_and(|track| track.id == max_track_id);
        let mut pending = Vec::with_capacity(batch.len());
        let mut reused = 0i64;
        for track in &batch {
            let existing_run = sqlx::query_scalar::<_, i64>(
                "SELECT run_id FROM up_next_lists WHERE user_id = ? AND track_id = ?",
            )
            .bind(run.user_id)
            .bind(track.id)
            .fetch_optional(pool)
            .await?;
            if existing_run == Some(run_id) {
                reused += 1;
                continue;
            }
            if track.available == 0 {
                pending.push(PendingList {
                    track_id: track.id,
                    status: "unavailable",
                    candidates: Vec::new(),
                });
                continue;
            }
            let candidates =
                mixes::rank_local_prefix(&snapshot, track.id, weights, options.candidate_limit)
                    .ok_or_else(|| {
                        anyhow!("playable Track {} missing from ranking snapshot", track.id)
                    })?;
            pending.push(PendingList {
                track_id: track.id,
                status: "ready",
                candidates,
            });
        }

        let mut tx = pool.begin().await?;
        if !run_is_processable(&mut tx, &run).await? {
            tx.rollback().await?;
            return Err(anyhow!(Superseded));
        }
        for list in &pending {
            sqlx::query("DELETE FROM up_next_candidates WHERE user_id = ? AND anchor_track_id = ?")
                .bind(run.user_id)
                .bind(list.track_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO up_next_lists (user_id, track_id, run_id, status, prepared_at) \
                 VALUES (?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) \
                 ON CONFLICT(user_id, track_id) DO UPDATE SET \
                   run_id = excluded.run_id, status = excluded.status, \
                   prepared_at = excluded.prepared_at",
            )
            .bind(run.user_id)
            .bind(list.track_id)
            .bind(run_id)
            .bind(list.status)
            .execute(&mut *tx)
            .await?;
            for (position, candidate) in list.candidates.iter().enumerate() {
                sqlx::query(
                    "INSERT INTO up_next_candidates (\
                        user_id, anchor_track_id, position, candidate_track_id, score\
                     ) VALUES (?, ?, ?, ?, ?)",
                )
                .bind(run.user_id)
                .bind(list.track_id)
                .bind(position as i64)
                .bind(candidate.id)
                .bind(candidate.score)
                .execute(&mut *tx)
                .await?;
            }
        }
        let last_track_id = batch.last().expect("nonempty batch").id;
        sqlx::query(
            "UPDATE up_next_runs SET \
                completed_tracks = completed_tracks + ?, reused_tracks = reused_tracks + ?, \
                last_track_id = ?, status = ?, \
                finished_at = CASE WHEN ? = 'completed' \
                  THEN strftime('%Y-%m-%dT%H:%M:%fZ', 'now') ELSE NULL END, \
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ?",
        )
        .bind(batch.len() as i64)
        .bind(reused)
        .bind(last_track_id)
        .bind(if final_batch {
            "completed"
        } else {
            "processing"
        })
        .bind(if final_batch {
            "completed"
        } else {
            "processing"
        })
        .bind(run_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        wait_for_test_gate(options, gate_index).await?;
        gate_index += 1;
        if !options.batch_delay.is_zero() {
            tokio::time::sleep(options.batch_delay).await;
        }
        if final_batch {
            return Ok(());
        }
    }
}

pub async fn process_after_scan(
    pool: &SqlitePool,
    weights: &MixWeights,
    options: &UpNextOptions,
) -> Result<()> {
    let result = process_after_scan_inner(pool, weights, options).await;
    match result {
        Err(error) if error.downcast_ref::<Superseded>().is_some() => Ok(()),
        Err(error) => {
            let message = format!("{error:#}");
            if let Err(status_error) = mark_scan_failed(pool, &message).await {
                tracing::error!(%status_error, "failed to record Up Next failure");
            }
            Err(error)
        }
        Ok(()) => Ok(()),
    }
}

async fn process_after_scan_inner(
    pool: &SqlitePool,
    weights: &MixWeights,
    options: &UpNextOptions,
) -> Result<()> {
    if options.batch_size == 0 || options.candidate_limit == 0 {
        anyhow::bail!("Up Next batch size and candidate limit must be positive");
    }
    let user_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = ?")
        .bind(HOST_ROLE)
        .fetch_one(pool)
        .await
        .context("failed to load Host User for Up Next preparation")?;
    let scanner_generation = library_generation(pool).await?;
    let ranking_date = Utc::now().date_naive().to_string();
    let weights_hash = weights_fingerprint(weights)?;
    let input_fingerprint = fingerprint(&(RANKER_VERSION, &ranking_date, &weights_hash))?;
    let state = load_state(pool).await?;
    let (run_id, already_completed) = prepare_run(
        pool,
        user_id,
        &scanner_generation,
        &input_fingerprint,
        state.input_revision,
        &ranking_date,
        &weights_hash,
        options,
    )
    .await?;
    if already_completed {
        return Ok(());
    }
    process_run(pool, run_id, weights, options).await
}
