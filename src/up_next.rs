use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, Sqlite, SqlitePool, Transaction};

use crate::metadata_coverage::corrections;
use crate::mixes::{MixWeights, PlayableTrack};

mod provenance;
mod refill;
mod worker;

pub use refill::{
    RefillError, RefillRequest, RefillResponse, RefillState, prepare_refill, refill_handler,
};
pub(crate) use worker::mark_scan_started_tx;
pub use worker::{mark_scan_failed, mark_scan_started, process_after_scan};

pub const RANKER_VERSION: &str = "local-up-next-v2";
pub(super) const RUN_COLUMNS: &str = "id, user_id, scanner_generation, ranker_version, \
     input_fingerprint, input_revision, ranking_date, weights_fingerprint, \
     candidate_limit, batch_size, status, total_tracks, scored_tracks, \
     completed_tracks, reused_tracks, score_cursor, last_track_id, ordered_tracks, \
     order_cursor_score, order_cursor_track_id, order_ready, worker_token, failure_message";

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
            batch_size: 256,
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
    pub scored_tracks: i64,
    pub score_cursor: i64,
    pub completed_tracks: i64,
    pub last_track_id: i64,
    pub ordered_tracks: i64,
    pub order_cursor_track_id: i64,
    pub reused_tracks: i64,
    pub candidate_limit: i64,
    pub batch_size: i64,
    pub order_ready: bool,
    pub worker_token: Option<String>,
    pub failure_message: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PreparedUpNext {
    pub status: String,
    pub anchor_track_id: i64,
    pub candidates: Vec<PlayableTrack>,
    pub provenance: Option<UpNextProvenance>,
    pub current_provenance: Option<UpNextProvenance>,
    /// Session-pinned credentials for the single exhaustion refill in #22.
    /// They are present only for a ready list and never make a stale new read valid.
    pub refill_run_id: Option<i64>,
    pub refill_after_position: Option<i64>,
}

#[derive(Debug, FromRow)]
pub(super) struct StateRow {
    pub current_run_id: Option<i64>,
    pub scan_state: String,
    pub scan_token: Option<String>,
    pub input_revision: i64,
    pub failure_message: Option<String>,
}

#[derive(Clone, Debug, FromRow)]
pub(super) struct RunRow {
    pub id: i64,
    pub user_id: i64,
    pub scanner_generation: String,
    pub ranker_version: String,
    pub input_fingerprint: String,
    pub input_revision: i64,
    pub ranking_date: String,
    pub weights_fingerprint: String,
    pub candidate_limit: i64,
    pub batch_size: i64,
    pub status: String,
    pub total_tracks: i64,
    pub scored_tracks: i64,
    pub completed_tracks: i64,
    pub reused_tracks: i64,
    pub score_cursor: i64,
    pub last_track_id: i64,
    pub ordered_tracks: i64,
    pub order_cursor_score: Option<f64>,
    pub order_cursor_track_id: i64,
    pub order_ready: i64,
    pub worker_token: Option<String>,
    pub failure_message: Option<String>,
}

#[derive(Debug)]
pub(super) struct RunInput<'a> {
    pub user_id: i64,
    pub worker_token: &'a str,
    pub scanner_generation: &'a str,
    pub input_fingerprint: &'a str,
    pub input_revision: i64,
    pub ranking_date: &'a str,
    pub weights_hash: &'a str,
    pub feedback_fingerprint: &'a str,
}

#[derive(Debug, FromRow)]
struct ListRow {
    run_id: i64,
    status: String,
    prepared_at: String,
}

pub(super) async fn load_state(pool: &SqlitePool) -> Result<StateRow> {
    sqlx::query_as::<_, StateRow>(
        "SELECT current_run_id, scan_state, scan_token, input_revision, failure_message \
         FROM up_next_state WHERE id = 1",
    )
    .fetch_one(pool)
    .await
    .context("failed to load Up Next state")
}

pub(super) async fn load_state_tx(tx: &mut Transaction<'_, Sqlite>) -> Result<StateRow> {
    sqlx::query_as::<_, StateRow>(
        "SELECT current_run_id, scan_state, scan_token, input_revision, failure_message \
         FROM up_next_state WHERE id = 1",
    )
    .fetch_one(&mut **tx)
    .await
    .context("failed to load Up Next state")
}

pub(super) async fn load_run(pool: &SqlitePool, run_id: i64) -> Result<Option<RunRow>> {
    let sql = format!("SELECT {RUN_COLUMNS} FROM up_next_runs WHERE id = ?");
    sqlx::query_as::<_, RunRow>(&sql)
        .bind(run_id)
        .fetch_optional(pool)
        .await
        .context("failed to load Up Next run")
}

pub(super) async fn load_run_tx(
    tx: &mut Transaction<'_, Sqlite>,
    run_id: i64,
) -> Result<Option<RunRow>> {
    let sql = format!("SELECT {RUN_COLUMNS} FROM up_next_runs WHERE id = ?");
    sqlx::query_as::<_, RunRow>(&sql)
        .bind(run_id)
        .fetch_optional(&mut **tx)
        .await
        .context("failed to load Up Next run")
}

pub(super) fn fingerprint(value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value).context("failed to serialize Up Next fingerprint")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

pub(super) fn weights_fingerprint(weights: &MixWeights) -> Result<String> {
    // Prepared v2 lists use only the local base score. Sonic and diversity
    // weights belong to request-specific Mix transitions, not this ordering.
    fingerprint(&(weights.genre, weights.history))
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
        && run.ranker_version == RANKER_VERSION
        && run.weights_fingerprint == weights_hash
        && run.ranking_date == ranking_date
}

struct CurrentRun {
    state: StateRow,
    run: Option<RunRow>,
    valid: bool,
}

async fn load_current_run_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    weights: &MixWeights,
) -> Result<CurrentRun> {
    let state = load_state_tx(tx).await?;
    let run = match state.current_run_id {
        Some(run_id) => load_run_tx(tx, run_id).await?,
        None => None,
    };
    let weights_hash = weights_fingerprint(weights)?;
    let ranking_date = Utc::now().date_naive().to_string();
    let valid = run
        .as_ref()
        .is_some_and(|run| run_is_current(&state, run, user_id, &weights_hash, &ranking_date));
    Ok(CurrentRun { state, run, valid })
}

async fn load_current_run(
    pool: &SqlitePool,
    user_id: i64,
    weights: &MixWeights,
) -> Result<CurrentRun> {
    let mut tx = pool.begin().await?;
    let current = load_current_run_tx(&mut tx, user_id, weights).await?;
    tx.commit().await?;
    Ok(current)
}

pub async fn status(pool: &SqlitePool, user_id: i64, weights: &MixWeights) -> Result<UpNextStatus> {
    let current = load_current_run(pool, user_id, weights).await?;
    let state_name = if current.state.scan_state != "idle" {
        current.state.scan_state.clone()
    } else if let Some(run) = current.run.as_ref()
        && run.user_id == user_id
        && !current.valid
    {
        "stale".to_string()
    } else {
        current
            .run
            .as_ref()
            .map(|run| run.status.clone())
            .unwrap_or_else(|| "pending".to_string())
    };
    let run = current.run.as_ref();

    Ok(UpNextStatus {
        state: state_name,
        scanner_generation: run.map(|run| run.scanner_generation.clone()),
        ranker_version: run.map(|run| run.ranker_version.clone()),
        ranking_date: run.map(|run| run.ranking_date.clone()),
        input_revision: current.state.input_revision,
        total_tracks: run.map_or(0, |run| run.total_tracks),
        scored_tracks: run.map_or(0, |run| run.scored_tracks),
        score_cursor: run.map_or(0, |run| run.score_cursor),
        completed_tracks: run.map_or(0, |run| run.completed_tracks),
        last_track_id: run.map_or(0, |run| run.last_track_id),
        ordered_tracks: run.map_or(0, |run| run.ordered_tracks),
        order_cursor_track_id: run.map_or(0, |run| run.order_cursor_track_id),
        reused_tracks: run.map_or(0, |run| run.reused_tracks),
        candidate_limit: run.map_or(0, |run| run.candidate_limit),
        batch_size: run.map_or(0, |run| run.batch_size),
        order_ready: run.is_some_and(|run| run.order_ready == 1),
        worker_token: run.and_then(|run| run.worker_token.clone()),
        failure_message: current
            .state
            .failure_message
            .or_else(|| run.and_then(|run| run.failure_message.clone())),
    })
}

pub async fn get_prepared_up_next(
    pool: &SqlitePool,
    user_id: i64,
    anchor_track_id: i64,
    weights: &MixWeights,
) -> Result<Option<PreparedUpNext>> {
    // One SQLite read snapshot keeps state, provenance, and candidate rows on
    // the same side of any concurrent rescan or list replacement.
    let mut tx = pool.begin().await?;
    let exists = sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM tracks WHERE id = ?)")
        .bind(anchor_track_id)
        .fetch_one(&mut *tx)
        .await
        .context("failed to check Up Next anchor Track")?;
    if exists != 1 {
        tx.commit().await?;
        return Ok(None);
    }

    let current = load_current_run_tx(&mut tx, user_id, weights).await?;
    let list = sqlx::query_as::<_, ListRow>(
        "SELECT run_id, status, prepared_at FROM up_next_lists \
         WHERE user_id = ? AND track_id = ?",
    )
    .bind(user_id)
    .bind(anchor_track_id)
    .fetch_optional(&mut *tx)
    .await
    .context("failed to load prepared Up Next list")?;
    let list_run = match list.as_ref() {
        Some(list) => load_run_tx(&mut tx, list.run_id).await?,
        None => None,
    };
    let list_is_current = current.valid
        && list.as_ref().is_some_and(|list| {
            current
                .run
                .as_ref()
                .is_some_and(|run| run.id == list.run_id)
        });

    let status = if list_is_current {
        list.as_ref()
            .map(|list| list.status.clone())
            .unwrap_or_else(|| "pending".to_string())
    } else if list.is_some() || (current.run.is_some() && current.state.scan_state != "idle") {
        "stale".to_string()
    } else {
        "pending".to_string()
    };
    let candidates = if status == "ready" {
        load_candidates_tx(&mut tx, user_id, anchor_track_id).await?
    } else {
        Vec::new()
    };
    let (refill_run_id, refill_after_position) = if status == "ready" {
        let list = list.as_ref().expect("a ready list has persistent state");
        let after_position =
            load_refill_after_position_tx(&mut tx, user_id, anchor_track_id, list.run_id).await?;
        (Some(list.run_id), Some(after_position))
    } else {
        (None, None)
    };
    let response = PreparedUpNext {
        status,
        anchor_track_id,
        candidates,
        provenance: match (list.as_ref(), list_run.as_ref()) {
            (Some(list), Some(run)) => Some(provenance(run, Some(list.prepared_at.clone()))),
            _ => None,
        },
        current_provenance: current.run.as_ref().map(|run| {
            let mut current_provenance = provenance(run, None);
            current_provenance.input_revision = current.state.input_revision;
            current_provenance
        }),
        refill_run_id,
        refill_after_position,
    };
    tx.commit().await?;
    Ok(Some(response))
}

async fn load_refill_after_position_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    anchor_track_id: i64,
    run_id: i64,
) -> Result<i64> {
    let position = sqlx::query_scalar::<_, Option<i64>>(
        "SELECT MAX(o.position) FROM up_next_candidates c \
         JOIN up_next_base_order o \
           ON o.run_id = ? AND o.track_id = c.candidate_track_id \
         WHERE c.user_id = ? AND c.anchor_track_id = ?",
    )
    .bind(run_id)
    .bind(user_id)
    .bind(anchor_track_id)
    .fetch_one(&mut **tx)
    .await
    .context("failed to load prepared Up Next refill cursor")?;
    // -1 is the exclusive cursor before global position zero. It is valid for
    // a ready empty list, whose exhaustion still makes exactly one local read.
    Ok(position.unwrap_or(-1))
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

async fn load_candidates_tx(
    tx: &mut Transaction<'_, Sqlite>,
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
    .fetch_all(&mut **tx)
    .await
    .context("failed to read prepared Up Next candidates")?;
    let mut candidates = build_candidates(rows);
    corrections::apply_to_playable_tracks_tx(tx, user_id, &mut candidates).await?;
    Ok(candidates)
}

async fn load_base_order_candidates_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    run_id: i64,
    after_position: i64,
    through_position: i64,
) -> Result<Vec<PlayableTrack>> {
    let rows = sqlx::query_as::<_, CandidateRow>(
        "SELECT o.position, o.track_id AS candidate_track_id, o.base_score AS score, \
                t.title, t.album_id, a.title AS album_title, \
                album_artist.name AS album_artist_name, t.duration_ms, \
                artist.name AS artist_name \
         FROM up_next_base_order o \
         JOIN tracks t ON t.id = o.track_id \
         JOIN media_files preferred \
           ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id \
         JOIN albums a ON a.id = t.album_id \
         JOIN artists album_artist ON album_artist.id = a.album_artist_id \
         LEFT JOIN track_artists ta ON ta.track_id = t.id \
         LEFT JOIN artists artist ON artist.id = ta.artist_id \
         WHERE o.run_id = ? AND o.position > ? AND o.position <= ? \
         ORDER BY o.position, ta.position, artist.name",
    )
    .bind(run_id)
    .bind(after_position)
    .bind(through_position)
    .fetch_all(&mut **tx)
    .await
    .context("failed to read refilled Up Next candidates")?;
    let mut candidates = build_candidates(rows);
    corrections::apply_to_playable_tracks_tx(tx, user_id, &mut candidates).await?;
    Ok(candidates)
}

fn build_candidates(rows: Vec<CandidateRow>) -> Vec<PlayableTrack> {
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

    builders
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
        .collect()
}

pub(crate) async fn invalidate_ranking_inputs_tx(tx: &mut Transaction<'_, Sqlite>) -> Result<()> {
    sqlx::query("UPDATE up_next_state SET input_revision = input_revision + 1 WHERE id = 1")
        .execute(&mut **tx)
        .await
        .context("failed to invalidate prepared Up Next ranking inputs")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weight_fingerprint_covers_only_prepared_base_score_inputs() {
        let weights = MixWeights::default();
        let mut mix_transitions = weights.clone();
        mix_transitions.sonic += 0.1;
        mix_transitions.diversity += 0.1;
        assert_eq!(
            weights_fingerprint(&weights).unwrap(),
            weights_fingerprint(&mix_transitions).unwrap()
        );

        let mut genre = weights.clone();
        genre.genre += 0.1;
        assert_ne!(
            weights_fingerprint(&weights).unwrap(),
            weights_fingerprint(&genre).unwrap()
        );
        let mut history = weights;
        history.history += 0.1;
        assert_ne!(
            weights_fingerprint(&mix_transitions).unwrap(),
            weights_fingerprint(&history).unwrap()
        );
    }
}
