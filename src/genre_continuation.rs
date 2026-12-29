use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::{Context, anyhow};
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRef, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, Sqlite, SqlitePool, Transaction};

use crate::db::HOST_ROLE;
use crate::metadata_coverage::corrections;
use crate::mixes::PlayableTrack;
use crate::placeholder::Placeholder;
use crate::routes::AppState;

pub const MAX_EXCLUSION_TRACKS: usize = 50;

#[derive(Clone, Debug)]
pub struct ContinuationState {
    pool: SqlitePool,
}

impl ContinuationState {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

impl FromRef<Arc<AppState>> for ContinuationState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        Self::new(state.pool.clone())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContinuationRequest {
    pub after_track_id: i64,
    #[serde(default)]
    pub exclude_track_ids: Vec<i64>,
}

#[derive(Debug, Serialize)]
pub struct ContinuationResponse {
    pub track: Option<PlayableTrack>,
    pub anchor_track_id: i64,
    pub matched_genres: Vec<String>,
    pub after_track_id: i64,
    pub wrapped: bool,
    pub exhausted: bool,
}

#[derive(Debug)]
pub enum ContinuationError {
    BadRequest(String),
    NotFound(String),
    Internal(anyhow::Error),
}

impl ContinuationError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::BadRequest(message) => (
                StatusCode::BAD_REQUEST,
                "invalid_continuation_request",
                message,
            ),
            Self::NotFound(message) => (StatusCode::NOT_FOUND, "track_not_found", message),
            Self::Internal(error) => {
                tracing::error!(%error, "Genre continuation failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "continuation_failed",
                    "Could not prepare same-genre continuation".to_string(),
                )
            }
        };
        (
            status,
            Json(serde_json::json!({ "error": { "code": code, "message": message } })),
        )
            .into_response()
    }
}

impl From<anyhow::Error> for ContinuationError {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}

impl From<sqlx::Error> for ContinuationError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(anyhow!(error))
    }
}

type ContinuationResult<T> = Result<T, ContinuationError>;

pub async fn continuation_handler(
    State(state): State<ContinuationState>,
    Path(anchor_track_id): Path<i64>,
    request: Result<Json<ContinuationRequest>, JsonRejection>,
) -> Result<Json<ContinuationResponse>, Response> {
    let Json(request) = request
        .map_err(|error| ContinuationError::BadRequest(error.body_text()).into_response())?;
    let user_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = ?")
        .bind(HOST_ROLE)
        .fetch_one(&state.pool)
        .await
        .map_err(|error| ContinuationError::from(error).into_response())?;
    let response = next_track(&state.pool, user_id, anchor_track_id, &request)
        .await
        .map_err(ContinuationError::into_response)?;
    Ok(Json(response))
}

async fn next_track(
    pool: &SqlitePool,
    user_id: i64,
    anchor_track_id: i64,
    request: &ContinuationRequest,
) -> ContinuationResult<ContinuationResponse> {
    validate_request(anchor_track_id, request)?;
    let mut tx = pool.begin().await?;
    let anchor_exists =
        sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM tracks WHERE id = ?)")
            .bind(anchor_track_id)
            .fetch_one(&mut *tx)
            .await?;
    if anchor_exists != 1 {
        return Err(ContinuationError::NotFound(format!(
            "Track {anchor_track_id} does not exist"
        )));
    }

    let anchor_genres = sqlx::query_scalar::<_, String>(
        "SELECT normalized_value FROM track_genres \
         WHERE track_id = ? AND normalized_value NOT IN ('', 'unknown') \
         ORDER BY normalized_value",
    )
    .bind(anchor_track_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut selected = select_candidate_tx(
        &mut tx,
        &anchor_genres,
        request.after_track_id,
        &request.exclude_track_ids,
    )
    .await?;
    let mut wrapped = false;
    if selected.is_none() && request.after_track_id > 0 {
        let mut wrap_exclusions = request.exclude_track_ids.clone();
        if !wrap_exclusions.contains(&request.after_track_id) {
            wrap_exclusions.push(request.after_track_id);
        }
        selected = select_candidate_tx(&mut tx, &anchor_genres, 0, &wrap_exclusions).await?;
        wrapped = true;
    }

    let Some(track_id) = selected else {
        tx.commit().await?;
        return Ok(ContinuationResponse {
            track: None,
            anchor_track_id,
            matched_genres: Vec::new(),
            after_track_id: request.after_track_id,
            wrapped,
            exhausted: true,
        });
    };

    let matched_genres = sqlx::query_scalar::<_, String>(
        "SELECT normalized_value FROM track_genres \
         WHERE track_id = ? AND normalized_value NOT IN ('', 'unknown') \
         ORDER BY normalized_value",
    )
    .bind(track_id)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .filter(|genre| anchor_genres.contains(genre))
    .collect();
    let track = load_playable_track_tx(&mut tx, user_id, track_id).await?;
    tx.commit().await?;

    Ok(ContinuationResponse {
        track: Some(track),
        anchor_track_id,
        matched_genres,
        after_track_id: track_id,
        wrapped,
        exhausted: false,
    })
}

async fn select_candidate_tx(
    tx: &mut Transaction<'_, Sqlite>,
    genres: &[String],
    after_track_id: i64,
    exclude_track_ids: &[i64],
) -> ContinuationResult<Option<i64>> {
    let mut selected = None;
    for genre in genres {
        let candidate = find_candidate_tx(tx, genre, after_track_id, exclude_track_ids).await?;
        if candidate.is_some_and(|id| selected.is_none_or(|current| id < current)) {
            selected = candidate;
        }
    }
    Ok(selected)
}

fn validate_request(anchor_track_id: i64, request: &ContinuationRequest) -> ContinuationResult<()> {
    if anchor_track_id <= 0 || request.after_track_id < 0 {
        return Err(ContinuationError::BadRequest(
            "anchor_track_id must be positive and after_track_id must be non-negative".to_string(),
        ));
    }
    if request.exclude_track_ids.len() > MAX_EXCLUSION_TRACKS {
        return Err(ContinuationError::BadRequest(format!(
            "exclude_track_ids must contain at most {MAX_EXCLUSION_TRACKS} Track IDs"
        )));
    }
    if request.exclude_track_ids.iter().any(|id| *id <= 0) {
        return Err(ContinuationError::BadRequest(
            "exclude_track_ids must contain positive Track IDs".to_string(),
        ));
    }
    let unique = request
        .exclude_track_ids
        .iter()
        .copied()
        .collect::<BTreeSet<_>>();
    if unique.len() != request.exclude_track_ids.len() {
        return Err(ContinuationError::BadRequest(
            "exclude_track_ids must be duplicate-free".to_string(),
        ));
    }
    Ok(())
}

async fn find_candidate_tx(
    tx: &mut Transaction<'_, Sqlite>,
    genre: &str,
    after_track_id: i64,
    exclude_track_ids: &[i64],
) -> ContinuationResult<Option<i64>> {
    let placeholders = vec!["?"; exclude_track_ids.len()].join(",");
    let exclusion_sql = if exclude_track_ids.is_empty() {
        String::new()
    } else {
        format!(" AND cg.track_id NOT IN ({placeholders})")
    };
    let sql = format!(
        "SELECT cg.track_id FROM track_genres cg \
         JOIN tracks t ON t.id = cg.track_id \
         JOIN media_files preferred \
           ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id \
         WHERE cg.normalized_value = ? AND cg.track_id > ?{exclusion_sql} \
         ORDER BY cg.track_id LIMIT 1"
    );
    let mut query = sqlx::query_scalar::<_, i64>(&sql)
        .bind(genre)
        .bind(after_track_id);
    for track_id in exclude_track_ids {
        query = query.bind(track_id);
    }
    Ok(query.fetch_optional(&mut **tx).await?)
}

#[derive(Debug, FromRow)]
struct PlayableTrackRow {
    id: i64,
    title: String,
    album_id: i64,
    album_title: String,
    album_artist_name: String,
    duration_ms: i64,
    artist_name: Option<String>,
}

async fn load_playable_track_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    track_id: i64,
) -> ContinuationResult<PlayableTrack> {
    let rows = sqlx::query_as::<_, PlayableTrackRow>(
        "SELECT t.id, t.title, t.album_id, a.title AS album_title, \
                album_artist.name AS album_artist_name, t.duration_ms, artist.name AS artist_name \
         FROM tracks t \
         JOIN media_files preferred \
           ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id \
         JOIN albums a ON a.id = t.album_id \
         JOIN artists album_artist ON album_artist.id = a.album_artist_id \
         LEFT JOIN track_artists ta ON ta.track_id = t.id \
         LEFT JOIN artists artist ON artist.id = ta.artist_id \
         WHERE t.id = ? ORDER BY ta.position, artist.name",
    )
    .bind(track_id)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load Genre continuation Track")?;
    let first = rows.first().ok_or_else(|| {
        ContinuationError::Internal(anyhow!("selected Track {track_id} is not playable"))
    })?;
    let artist_names = rows
        .iter()
        .filter_map(|row| row.artist_name.as_deref())
        .collect::<Vec<_>>();
    let artist_names = if artist_names.is_empty() {
        first.album_artist_name.clone()
    } else {
        artist_names.join(", ")
    };
    let mut tracks = vec![PlayableTrack {
        id: first.id,
        title: first.title.clone(),
        artist_names,
        album_id: first.album_id,
        album_title: first.album_title.clone(),
        duration_ms: first.duration_ms,
        url: format!("/tracks/{track_id}"),
        audio_url: format!("/tracks/{track_id}/audio"),
        album_placeholder_svg: Placeholder::from_name(&first.album_title).svg(),
        score: 0.0,
        score_display: "0.000".to_string(),
    }];
    corrections::apply_to_playable_tracks_tx(tx, user_id, &mut tracks).await?;
    Ok(tracks.remove(0))
}
