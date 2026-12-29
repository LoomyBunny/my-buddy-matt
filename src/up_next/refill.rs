use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Display, Formatter};
use std::sync::Arc;

use anyhow::{Context, anyhow};
use axum::Json;
use axum::extract::{FromRef, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{Sqlite, SqlitePool, Transaction};

use super::{
    ListRow, RANKER_VERSION, load_candidate_range_tx, load_current_run_tx, provenance,
    weights_fingerprint,
};
use crate::db::HOST_ROLE;
use crate::mixes::{MixWeights, PlayableTrack};
use crate::routes::AppState;
use crate::up_next::UpNextProvenance;

#[derive(Clone, Debug)]
pub struct RefillState {
    pool: SqlitePool,
    weights: MixWeights,
}

impl RefillState {
    pub fn new(pool: SqlitePool, weights: MixWeights) -> Self {
        Self { pool, weights }
    }
}

impl FromRef<Arc<AppState>> for RefillState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        Self::new(state.pool.clone(), state.mix_weights.clone())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RefillRequest {
    pub anchor_track_id: i64,
    /// Immutable prepared run captured by the Session's initial ready read.
    pub run_id: i64,
    /// Exclusive prepared-list position captured by that same read. v3 list
    /// positions index the anchor's own total order (genuine shared-genre
    /// matches first, then neutral global-order backfill).
    pub after_position: i64,
    /// Every Track already in the client-held Session, in Queue order.
    #[serde(default)]
    pub exclude_track_ids: Vec<i64>,
    /// Client attestation that this is the final Queue entry (zero-based).
    pub queue_index: i64,
    /// Track Playback ID for that final entry; skips remain client-held evidence.
    pub final_track_playback_id: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct RefillResponse {
    pub status: String,
    pub session_id: String,
    pub anchor_track_id: i64,
    pub run_id: i64,
    pub candidates: Vec<PlayableTrack>,
    /// Provenance of the immutable snapshot pinned by this Session.
    pub provenance: UpNextProvenance,
    /// Current input revision is reported separately; it does not re-rank this Queue.
    pub current_provenance: UpNextProvenance,
    pub after_position: i64,
    pub next_position: i64,
    pub prepared_count: usize,
    pub reused_count: usize,
    /// True when the anchor's total order has no rows beyond this refill batch.
    pub exhausted: bool,
}

#[derive(Debug)]
pub enum RefillError {
    BadRequest(String),
    NotFound(String),
    NotReady(String),
    NotExhausted(String),
    Internal(anyhow::Error),
}

impl Display for RefillError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(message)
            | Self::NotFound(message)
            | Self::NotReady(message)
            | Self::NotExhausted(message) => formatter.write_str(message),
            Self::Internal(error) => write!(formatter, "{error:#}"),
        }
    }
}

impl std::error::Error for RefillError {}

impl From<anyhow::Error> for RefillError {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}

impl From<sqlx::Error> for RefillError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(anyhow::Error::new(error))
    }
}

fn validate_client_id(value: &str, field: &str) -> Result<(), RefillError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
    {
        return Err(RefillError::BadRequest(format!(
            "{field} must be 1-128 ASCII letters, digits, '-', '_', '.', or ':'"
        )));
    }
    Ok(())
}

fn validate_request(request: &RefillRequest) -> Result<BTreeSet<i64>, RefillError> {
    if request.anchor_track_id <= 0 || request.run_id <= 0 || request.after_position < -1 {
        return Err(RefillError::BadRequest(
            "anchor_track_id and run_id must be positive and after_position must be at least -1"
                .to_string(),
        ));
    }
    if request
        .exclude_track_ids
        .iter()
        .any(|track_id| *track_id <= 0)
    {
        return Err(RefillError::BadRequest(
            "exclude_track_ids must contain positive Track IDs".to_string(),
        ));
    }
    if request.exclude_track_ids.is_empty() {
        return Err(RefillError::BadRequest(
            "exclude_track_ids must contain the Session Queue".to_string(),
        ));
    }
    let excluded = request
        .exclude_track_ids
        .iter()
        .copied()
        .collect::<BTreeSet<_>>();
    if excluded.len() != request.exclude_track_ids.len() {
        return Err(RefillError::BadRequest(
            "exclude_track_ids must be a duplicate-free Queue in order".to_string(),
        ));
    }
    validate_client_id(&request.final_track_playback_id, "final_track_playback_id")?;
    if request.queue_index < 0 {
        return Err(RefillError::BadRequest(
            "queue_index must be non-negative".to_string(),
        ));
    }
    let queue_len = i64::try_from(request.exclude_track_ids.len())
        .map_err(|_| RefillError::BadRequest("exclude_track_ids is too large".to_string()))?;
    if request.queue_index != queue_len - 1 {
        return Err(RefillError::NotExhausted(
            "refill requires the client-attested final Queue index".to_string(),
        ));
    }
    Ok(excluded)
}

async fn validate_exhaustion_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    request: &RefillRequest,
    excluded: &BTreeSet<i64>,
) -> Result<(), RefillError> {
    if request.exclude_track_ids.first() != Some(&request.anchor_track_id) {
        return Err(RefillError::NotExhausted(
            "the Session Queue must start with its anchor Track".to_string(),
        ));
    }

    if request.after_position == -1 {
        let candidate_count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM up_next_candidates \
             WHERE user_id = ? AND anchor_track_id = ?",
        )
        .bind(user_id)
        .bind(request.anchor_track_id)
        .fetch_one(&mut **tx)
        .await?;
        if candidate_count != 0 {
            return Err(RefillError::BadRequest(
                "the -1 refill cursor is only valid for a ready empty list".to_string(),
            ));
        }
        return Ok(());
    }

    let cursor_exists = sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS( \
           SELECT 1 FROM up_next_candidates \
           WHERE user_id = ? AND anchor_track_id = ? AND position = ?\
         )",
    )
    .bind(user_id)
    .bind(request.anchor_track_id)
    .bind(request.after_position)
    .fetch_one(&mut **tx)
    .await?;
    if cursor_exists != 1 {
        return Err(RefillError::BadRequest(
            "after_position does not belong to this prepared list".to_string(),
        ));
    }

    // Candidates after the cursor may have been shared by another Session.
    // Check exclusion consistency only through the attested final-Queue cursor;
    // this also keeps an identical retry valid after another Session appends work.
    // Queue membership itself is not independent evidence of media consumption.
    let consumed = sqlx::query_as::<_, (i64,)>(
        "SELECT candidate_track_id FROM up_next_candidates \
         WHERE user_id = ? AND anchor_track_id = ? AND position <= ? \
         ORDER BY position",
    )
    .bind(user_id)
    .bind(request.anchor_track_id)
    .bind(request.after_position)
    .fetch_all(&mut **tx)
    .await?;
    if consumed
        .iter()
        .any(|candidate| !excluded.contains(&candidate.0))
    {
        return Err(RefillError::NotExhausted(
            "every prepared candidate through the refill cursor must be included in the Session exclusions"
                .to_string(),
        ));
    }
    Ok(())
}

#[derive(Debug)]
struct TotalOrderRow {
    track_id: i64,
    score: f64,
}

/// Recompute the bounded prefix of the anchor's v3 total order needed to
/// serve one refill (#31). The total order is genuine shared-genre matches
/// first (base_score DESC, Track ID ASC), then neutral global-order backfill;
/// stored list positions are indices into it, so recomputation is
/// deterministic and identical retries append nothing.
///
/// Reads stay bounded by `needed` (stored list length + candidate limit):
/// per-genre prefixes of length `needed + 1` are exact for the merged prefix
/// — the anchor can occupy at most one prefix position per genre, and a Track
/// beyond that position in every shared genre already has at least `needed`
/// non-anchor genuine matches ahead of it. When the genuine set is shorter
/// than `needed` it is complete, so the backfill scan skips only those Track
/// IDs plus the anchor. An anchor with no known genre has an empty genuine
/// set, which reproduces the documented global-prefix fallback.
async fn load_total_order_prefix_tx(
    tx: &mut Transaction<'_, Sqlite>,
    run_id: i64,
    anchor_track_id: i64,
    needed: usize,
    scan_batch_size: usize,
) -> Result<Vec<TotalOrderRow>, RefillError> {
    let genre_prefix = needed
        .checked_add(1)
        .ok_or_else(|| RefillError::Internal(anyhow!("prepared Up Next refill cursor overflow")))?;
    let genuine_rows = sqlx::query_as::<_, (i64, f64)>(
        "SELECT g.track_id, g.base_score \
         FROM up_next_track_genres ag \
         JOIN up_next_genre_order g \
           ON g.run_id = ag.run_id AND g.normalized_value = ag.normalized_value \
          AND g.position < ? \
         WHERE ag.run_id = ? AND ag.track_id = ? AND g.track_id <> ?",
    )
    .bind(genre_prefix as i64)
    .bind(run_id)
    .bind(anchor_track_id)
    .bind(anchor_track_id)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load refill genuine matches")?;
    let mut genuine: BTreeMap<i64, f64> = BTreeMap::new();
    for (track_id, score) in genuine_rows {
        genuine.insert(track_id, score);
    }
    let mut rows: Vec<TotalOrderRow> = genuine
        .into_iter()
        .map(|(track_id, score)| TotalOrderRow { track_id, score })
        .collect();
    rows.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.track_id.cmp(&right.track_id))
    });
    rows.truncate(needed);

    if rows.len() < needed {
        let genuine_ids: BTreeSet<i64> = rows.iter().map(|row| row.track_id).collect();
        let mut remaining = needed - rows.len();
        let mut cursor = -1i64;
        while remaining > 0 {
            let batch = sqlx::query_as::<_, (i64, i64, f64)>(
                "SELECT position, track_id, base_score FROM up_next_base_order \
                 WHERE run_id = ? AND position > ? ORDER BY position LIMIT ?",
            )
            .bind(run_id)
            .bind(cursor)
            .bind(scan_batch_size as i64)
            .fetch_all(&mut **tx)
            .await
            .context("failed to scan refill backfill order")?;
            if batch.is_empty() {
                break;
            }
            cursor = batch.last().expect("nonempty batch").0;
            for (_, track_id, score) in batch {
                if track_id == anchor_track_id || genuine_ids.contains(&track_id) {
                    continue;
                }
                rows.push(TotalOrderRow { track_id, score });
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
        }
    }
    Ok(rows)
}

/// Prepare one bounded continuation of an existing local prepared list.
///
/// This function performs only local SQLite reads/writes. The caller supplies
/// the original run/cursor, final-Queue attestation, and every Session Track.
/// The database rejects a non-final index or inconsistent exclusion prefix and
/// makes an identical retry idempotent. As with player-reported Full Listen
/// evidence, the attestation is not independent verification of media consumption.
/// Full Listen, feedback, and Enrichment revisions do not re-rank an active
/// Session: its refill remains pinned to the original run. A newer scan/run rejects it.
pub async fn prepare_refill(
    pool: &SqlitePool,
    user_id: i64,
    session_id: &str,
    request: RefillRequest,
    weights: &MixWeights,
) -> Result<RefillResponse, RefillError> {
    validate_client_id(session_id, "session_id")?;
    let excluded = validate_request(&request)?;
    let mut tx = crate::db::begin_immediate(pool).await?;

    let anchor_exists =
        sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM tracks WHERE id = ?)")
            .bind(request.anchor_track_id)
            .fetch_one(&mut *tx)
            .await?;
    if anchor_exists != 1 {
        tx.rollback().await?;
        return Err(RefillError::NotFound(
            "Up Next anchor Track not found".to_string(),
        ));
    }

    let current = load_current_run_tx(&mut tx, user_id, weights).await?;
    let weights_hash = weights_fingerprint(weights)?;
    let ranking_date = Utc::now().date_naive().to_string();
    let compatible = current.run.as_ref().is_some_and(|run| {
        current.state.current_run_id == Some(request.run_id)
            && run.id == request.run_id
            && current.state.scan_state == "idle"
            && run.user_id == user_id
            && run.ranker_version == RANKER_VERSION
            && run.weights_fingerprint == weights_hash
            && run.ranking_date == ranking_date
    });
    // Deliberately do not require current.valid here. input_revision may have
    // advanced because this active Session earned a Full Listen. New prepared
    // reads still use current.valid and remain stale; this continuation keeps
    // the fixed Queue on its original immutable snapshot instead of re-ranking.
    if !compatible {
        tx.rollback().await?;
        return Err(RefillError::NotReady(
            "the Session's prepared Up Next run is no longer current".to_string(),
        ));
    }
    let run = current
        .run
        .as_ref()
        .expect("compatible current run must exist");

    let list = sqlx::query_as::<_, ListRow>(
        "SELECT run_id, status, prepared_at FROM up_next_lists \
         WHERE user_id = ? AND track_id = ?",
    )
    .bind(user_id)
    .bind(request.anchor_track_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(list) = list else {
        tx.rollback().await?;
        return Err(RefillError::NotReady(
            "the anchor has no prepared Up Next list".to_string(),
        ));
    };
    if list.run_id != request.run_id || list.status != "ready" {
        tx.rollback().await?;
        return Err(RefillError::NotReady(
            "the anchor's prepared Up Next list is not ready for this Session".to_string(),
        ));
    }

    validate_exhaustion_tx(&mut tx, user_id, &request, &excluded).await?;

    let query_limit = run.candidate_limit.checked_add(1).ok_or_else(|| {
        RefillError::Internal(anyhow!("prepared Up Next candidate limit overflow"))
    })?;
    let candidate_limit = usize::try_from(run.candidate_limit).map_err(|_| {
        RefillError::Internal(anyhow!("prepared Up Next candidate limit is not supported"))
    })?;
    // Rows needed from the start of the total order to serve this cursor,
    // plus one extra row to detect exhaustion. The cursor is validated above
    // against stored list positions, so this stays bounded by list length.
    let skip = usize::try_from(request.after_position + 1).map_err(|_| {
        RefillError::Internal(anyhow!("prepared Up Next refill cursor is not supported"))
    })?;
    let prefix_needed = skip
        .checked_add(query_limit as usize)
        .ok_or_else(|| RefillError::Internal(anyhow!("prepared Up Next refill cursor overflow")))?;
    let scan_batch_size = usize::try_from(run.batch_size).map_err(|_| {
        RefillError::Internal(anyhow!("prepared Up Next batch size is not supported"))
    })?;
    let total_prefix = load_total_order_prefix_tx(
        &mut tx,
        run.id,
        request.anchor_track_id,
        prefix_needed,
        scan_batch_size,
    )
    .await?;
    let batch_all: Vec<TotalOrderRow> = total_prefix
        .into_iter()
        .skip(skip)
        .take(query_limit as usize)
        .collect();
    let has_more = batch_all.len() > candidate_limit;
    let batch: Vec<TotalOrderRow> = batch_all.into_iter().take(candidate_limit).collect();
    // List positions are total-order indices, so appends continue exactly
    // after the cursor and never reorder existing rows.
    let next_position = request.after_position + batch.len() as i64;

    let mut prepared_count = 0usize;
    for (offset, row) in batch.iter().enumerate() {
        let position = request
            .after_position
            .checked_add(1 + offset as i64)
            .ok_or_else(|| {
                RefillError::Internal(anyhow!("prepared candidate position overflow"))
            })?;
        let inserted = sqlx::query(
            "INSERT INTO up_next_candidates (\
                user_id, anchor_track_id, position, candidate_track_id, score\
             ) VALUES (?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(request.anchor_track_id)
        .bind(position)
        .bind(row.track_id)
        .bind(row.score)
        .execute(&mut *tx)
        .await?;
        prepared_count += inserted.rows_affected() as usize;
    }

    let mut prepared_at = list.prepared_at;
    if prepared_count > 0 {
        sqlx::query(
            "UPDATE up_next_lists SET prepared_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE user_id = ? AND track_id = ? AND run_id = ?",
        )
        .bind(user_id)
        .bind(request.anchor_track_id)
        .bind(run.id)
        .execute(&mut *tx)
        .await?;
        prepared_at = sqlx::query_scalar::<_, String>(
            "SELECT prepared_at FROM up_next_lists WHERE user_id = ? AND track_id = ?",
        )
        .bind(user_id)
        .bind(request.anchor_track_id)
        .fetch_one(&mut *tx)
        .await?;
    }

    let candidates = load_candidate_range_tx(
        &mut tx,
        user_id,
        request.anchor_track_id,
        request.after_position,
        next_position,
    )
    .await?
    .into_iter()
    .filter(|track| !excluded.contains(&track.id) && track.id != request.anchor_track_id)
    .collect();
    let stored_provenance = provenance(run, Some(prepared_at));
    let mut current_provenance = provenance(run, None);
    current_provenance.input_revision = current.state.input_revision;
    let response = RefillResponse {
        status: "ready".to_string(),
        session_id: session_id.to_string(),
        anchor_track_id: request.anchor_track_id,
        run_id: run.id,
        candidates,
        provenance: stored_provenance,
        current_provenance,
        after_position: request.after_position,
        next_position,
        prepared_count,
        reused_count: batch.len() - prepared_count,
        exhausted: !has_more,
    };
    tx.commit().await?;
    Ok(response)
}

fn error_response(error: RefillError) -> Response {
    let (status, code, message) = match error {
        RefillError::BadRequest(message) => (StatusCode::BAD_REQUEST, "invalid_request", message),
        RefillError::NotFound(message) => (StatusCode::NOT_FOUND, "not_found", message),
        RefillError::NotReady(message) => (StatusCode::CONFLICT, "up_next_not_ready", message),
        RefillError::NotExhausted(message) => {
            (StatusCode::CONFLICT, "up_next_not_exhausted", message)
        }
        RefillError::Internal(error) => {
            tracing::error!(%error, "Up Next refill failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "internal server error".to_string(),
            )
        }
    };
    (
        status,
        Json(serde_json::json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

/// Public handler for the main integrator's single shared-route addition.
pub async fn refill_handler(
    State(state): State<RefillState>,
    Path(session_id): Path<String>,
    Json(request): Json<RefillRequest>,
) -> Result<Json<RefillResponse>, Response> {
    let user_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = ?")
        .bind(HOST_ROLE)
        .fetch_one(&state.pool)
        .await
        .map_err(|error| {
            error_response(RefillError::Internal(
                anyhow::Error::new(error).context("failed to load Host User for Up Next refill"),
            ))
        })?;
    prepare_refill(&state.pool, user_id, &session_id, request, &state.weights)
        .await
        .map(Json)
        .map_err(error_response)
}
