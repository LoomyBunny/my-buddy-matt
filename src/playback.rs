use std::fmt::{Display, Formatter};

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Local, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::sqlite::SqliteConnection;
use sqlx::{FromRow, Sqlite, SqlitePool, Transaction};

use crate::mixes::MixKind;
use crate::up_next;

static FULL_LISTEN_WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SelectionKind {
    Track,
    Album,
    Mix,
}

impl SelectionKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Track => "track",
            Self::Album => "album",
            Self::Mix => "mix",
        }
    }

    pub fn is_track(self) -> bool {
        self == Self::Track
    }

    pub fn context_label(self) -> &'static str {
        match self {
            Self::Track => "Track",
            Self::Album => "Album",
            Self::Mix => "Mix",
        }
    }

    fn from_str(value: &str) -> Option<Self> {
        match value {
            "track" => Some(Self::Track),
            "album" => Some(Self::Album),
            "mix" => Some(Self::Mix),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum PlaybackError {
    BadRequest(String),
    NotFound(String),
    Conflict(String),
    ThresholdNotMet(String),
    Internal(anyhow::Error),
}

impl Display for PlaybackError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(message)
            | Self::NotFound(message)
            | Self::Conflict(message)
            | Self::ThresholdNotMet(message) => formatter.write_str(message),
            Self::Internal(error) => write!(formatter, "{error:#}"),
        }
    }
}

impl std::error::Error for PlaybackError {}

fn internal<E>(error: E, context: &'static str) -> PlaybackError
where
    E: std::error::Error + Send + Sync + 'static,
{
    PlaybackError::Internal(anyhow::Error::new(error).context(context))
}

fn invalid_data(message: impl Into<String>) -> PlaybackError {
    PlaybackError::Internal(anyhow::anyhow!(message.into()))
}

pub fn error_response(error: PlaybackError) -> Response {
    let (status, code, message) = match error {
        PlaybackError::BadRequest(message) => (StatusCode::BAD_REQUEST, "invalid_request", message),
        PlaybackError::NotFound(message) => (StatusCode::NOT_FOUND, "not_found", message),
        PlaybackError::Conflict(message) => (StatusCode::CONFLICT, "id_conflict", message),
        PlaybackError::ThresholdNotMet(message) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "full_listen_threshold_not_met",
            message,
        ),
        PlaybackError::Internal(error) => {
            tracing::error!(%error, "Playback Session request failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "internal server error".to_string(),
            )
        }
    };
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FullListenRequest {
    session: SessionMetadataRequest,
    track_id: i64,
    /// Media duration reported by the player, retained as audit evidence.
    duration_ms: i64,
    /// Accumulated media content heard, excluding pauses, buffering, and seeks.
    listened_ms: i64,
    position_ms: i64,
    crossed_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionMetadataRequest {
    selection: SelectionRequest,
    starting_track_id: i64,
    starting_track_playback_id: String,
    started_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionRequest {
    pub kind: SelectionKind,
    pub id: i64,
}

impl FullListenRequest {
    fn normalize_and_validate(&mut self) -> Result<(), PlaybackError> {
        if self.track_id <= 0
            || self.session.starting_track_id <= 0
            || self.session.selection.id <= 0
        {
            return Err(PlaybackError::BadRequest(
                "Track, Album, and Mix IDs must be positive integers".to_string(),
            ));
        }
        if self.duration_ms <= 0 {
            return Err(PlaybackError::BadRequest(
                "duration_ms must be a positive integer".to_string(),
            ));
        }
        if self.listened_ms < 0 || self.position_ms < 0 {
            return Err(PlaybackError::BadRequest(
                "listened_ms and position_ms must be non-negative".to_string(),
            ));
        }
        if self.position_ms > self.duration_ms {
            return Err(PlaybackError::BadRequest(
                "position_ms cannot exceed the reported duration_ms".to_string(),
            ));
        }
        validate_client_id(
            &self.session.starting_track_playback_id,
            "starting_track_playback_id",
        )?;
        self.session.started_at = normalize_timestamp(&self.session.started_at, "started_at")?;
        self.crossed_at = normalize_timestamp(&self.crossed_at, "crossed_at")?;
        if self.crossed_at < self.session.started_at {
            return Err(PlaybackError::BadRequest(
                "crossed_at cannot be earlier than the Session's started_at".to_string(),
            ));
        }
        Ok(())
    }
}

fn validate_client_id(value: &str, field: &str) -> Result<(), PlaybackError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
    {
        return Err(PlaybackError::BadRequest(format!(
            "{field} must be 1-128 ASCII letters, digits, '-', '_', '.', or ':'"
        )));
    }
    Ok(())
}

fn normalize_timestamp(value: &str, field: &str) -> Result<String, PlaybackError> {
    DateTime::parse_from_rfc3339(value)
        .map(|timestamp| {
            timestamp
                .with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Millis, true)
        })
        .map_err(|_| PlaybackError::BadRequest(format!("{field} must be an RFC 3339 timestamp")))
}

fn fingerprint<T: Serialize>(domain: &str, value: &T) -> Result<String, PlaybackError> {
    let bytes = serde_json::to_vec(&(domain, value))
        .map_err(|error| internal(error, "failed to serialize idempotency fingerprint"))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

#[derive(FromRow)]
struct TrackIdentity {
    id: i64,
    title: String,
    album_id: i64,
    album_title: String,
    duration_ms: i64,
    media_file_id: i64,
    media_file_path: String,
    artist_names: String,
}

async fn load_track_identity(
    transaction: &mut Transaction<'_, Sqlite>,
    track_id: i64,
) -> Result<TrackIdentity, PlaybackError> {
    sqlx::query_as::<_, TrackIdentity>(
        "SELECT t.id, t.title, t.album_id, a.title AS album_title, t.duration_ms, \
            mf.id AS media_file_id, mf.path AS media_file_path, \
            COALESCE(( \
              SELECT group_concat(name, ', ') FROM ( \
                SELECT ar.name AS name FROM track_artists ta \
                JOIN artists ar ON ar.id = ta.artist_id \
                WHERE ta.track_id = t.id ORDER BY ta.position, ar.name \
              ) \
            ), album_artist.name) AS artist_names \
         FROM tracks t \
         JOIN albums a ON a.id = t.album_id \
         JOIN artists album_artist ON album_artist.id = a.album_artist_id \
         JOIN media_files mf ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id \
         WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| internal(error, "failed to load Track for Full Listen"))?
    .ok_or_else(|| {
        PlaybackError::NotFound("Track not found or has no preferred Media File".to_string())
    })
}

#[derive(FromRow)]
struct FullListenRow {
    id: i64,
    session_id: String,
    track_playback_id: String,
    track_id: i64,
    album_id: i64,
    media_file_id: Option<i64>,
    track_title: String,
    track_artist_names: String,
    album_title: String,
    media_file_path: String,
    duration_ms: i64,
    reported_duration_ms: i64,
    duration_source: String,
    listened_ms: i64,
    position_ms: i64,
    crossed_at: String,
    recorded_at: String,
    request_hash: String,
    starting_track_playback_id: String,
    selected_mix_id: Option<i64>,
    counts_toward_mix: i64,
}

const FULL_LISTEN_SELECT: &str = "SELECT fl.id, fl.session_id, fl.track_playback_id, \
    fl.track_id, fl.album_id, fl.media_file_id, fl.track_title, fl.track_artist_names, \
    fl.album_title, fl.media_file_path, fl.duration_ms, fl.reported_duration_ms, \
    fl.duration_source, fl.listened_ms, fl.position_ms, fl.crossed_at, fl.recorded_at, \
    fl.request_hash, ps.starting_track_playback_id, ps.selected_mix_id, \
    CASE WHEN ps.selection_kind = 'mix' AND EXISTS ( \
      SELECT 1 FROM mix_tracks mt \
      WHERE mt.mix_id = ps.selected_mix_id AND mt.track_id = fl.track_id \
    ) THEN 1 ELSE 0 END AS counts_toward_mix \
    FROM track_full_listens fl \
    JOIN playback_sessions ps ON ps.user_id = fl.user_id AND ps.id = fl.session_id ";

async fn load_full_listen_by_playback(
    connection: &mut SqliteConnection,
    user_id: i64,
    track_playback_id: &str,
) -> Result<Option<FullListenRow>, PlaybackError> {
    let sql = format!("{FULL_LISTEN_SELECT} WHERE fl.user_id = ? AND fl.track_playback_id = ?");
    sqlx::query_as::<_, FullListenRow>(&sql)
        .bind(user_id)
        .bind(track_playback_id)
        .fetch_optional(connection)
        .await
        .map_err(|error| internal(error, "failed to load existing Full Listen"))
}

#[derive(Clone, Debug, Serialize)]
pub struct FullListenTrack {
    pub id: i64,
    pub title: String,
    pub artist_names: String,
    pub album_id: i64,
    pub album_title: String,
    pub media_file_id: Option<i64>,
    pub media_file_path: String,
    pub url: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct FullListenResponse {
    pub id: i64,
    pub session_id: String,
    pub track_playback_id: String,
    pub track: FullListenTrack,
    pub duration_ms: i64,
    pub reported_duration_ms: i64,
    pub duration_source: String,
    pub listened_ms: i64,
    pub position_ms: i64,
    pub crossed_at: String,
    pub recorded_at: String,
    pub is_autoplay: bool,
    pub mix_id: Option<i64>,
    pub counts_toward_mix: bool,
}

/// Server fallback for the browser's locale-aware timestamp formatter. The
/// exact RFC 3339 value remains in datetime/title attributes and in Details.
fn display_timestamp(value: &str) -> String {
    DateTime::parse_from_rfc3339(value)
        .map(|timestamp| {
            timestamp
                .with_timezone(&Local)
                .format("%b %-d, %Y · %-I:%M %p")
                .to_string()
        })
        .unwrap_or_else(|_| value.to_string())
}

impl FullListenResponse {
    pub fn crossed_at_display(&self) -> String {
        display_timestamp(&self.crossed_at)
    }

    pub fn recorded_at_display(&self) -> String {
        display_timestamp(&self.recorded_at)
    }

    fn from_row(row: FullListenRow) -> Self {
        let is_autoplay = row.track_playback_id != row.starting_track_playback_id;
        Self {
            id: row.id,
            session_id: row.session_id,
            track_playback_id: row.track_playback_id,
            track: FullListenTrack {
                id: row.track_id,
                title: row.track_title,
                artist_names: row.track_artist_names,
                album_id: row.album_id,
                album_title: row.album_title,
                media_file_id: row.media_file_id,
                media_file_path: row.media_file_path,
                url: format!("/tracks/{}", row.track_id),
            },
            duration_ms: row.duration_ms,
            reported_duration_ms: row.reported_duration_ms,
            duration_source: row.duration_source,
            listened_ms: row.listened_ms,
            position_ms: row.position_ms,
            crossed_at: row.crossed_at,
            recorded_at: row.recorded_at,
            is_autoplay,
            mix_id: row.selected_mix_id,
            counts_toward_mix: row.counts_toward_mix == 1,
        }
    }
}

pub struct RecordFullListenOutcome {
    pub created: bool,
    pub full_listen: FullListenResponse,
}

#[derive(FromRow)]
struct ExistingSession {
    metadata_hash: String,
}

#[derive(FromRow)]
struct SessionPlaybackIdentity {
    session_id: String,
    starting_track_playback_id: String,
    starting_track_id: i64,
}

/// Track Playback IDs share one per-User namespace across Session starting
/// playbacks (including skipped starts) and stored Full Listens. Repeating the
/// starting ID on later Full Listens in the same Session is valid; reusing an
/// ID in another Session or for another Track is not.
async fn validate_playback_id_reuse(
    transaction: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    session_id: &str,
    track_playback_id: &str,
    request: &FullListenRequest,
) -> Result<(), PlaybackError> {
    let starting_playback_id = &request.session.starting_track_playback_id;
    let session_identities = sqlx::query_as::<_, SessionPlaybackIdentity>(
        "SELECT id AS session_id, starting_track_playback_id, starting_track_id \
         FROM playback_sessions \
         WHERE user_id = ? AND starting_track_playback_id IN (?, ?)",
    )
    .bind(user_id)
    .bind(track_playback_id)
    .bind(starting_playback_id)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|error| internal(error, "failed to validate Track Playback ID reuse"))?;

    for identity in session_identities {
        if identity.starting_track_playback_id == track_playback_id
            && (identity.session_id != session_id || identity.starting_track_id != request.track_id)
        {
            return Err(PlaybackError::Conflict(
                "track_playback_id is already assigned to a different Track Playback".to_string(),
            ));
        }
        if identity.starting_track_playback_id == starting_playback_id.as_str()
            && (identity.session_id != session_id
                || identity.starting_track_id != request.session.starting_track_id)
        {
            return Err(PlaybackError::Conflict(
                "starting_track_playback_id is already assigned to a different Track Playback"
                    .to_string(),
            ));
        }
    }

    let existing_starting_listen = sqlx::query_as::<_, (String, i64)>(
        "SELECT session_id, track_id FROM track_full_listens \
         WHERE user_id = ? AND track_playback_id = ?",
    )
    .bind(user_id)
    .bind(starting_playback_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| internal(error, "failed to validate starting Track Playback ID reuse"))?;
    if let Some((existing_session_id, existing_track_id)) = existing_starting_listen
        && (existing_session_id != session_id
            || existing_track_id != request.session.starting_track_id)
    {
        return Err(PlaybackError::Conflict(
            "starting_track_playback_id is already assigned to a different Track Playback"
                .to_string(),
        ));
    }
    Ok(())
}

struct ResolvedSession {
    selection_title: String,
    starting_track: TrackIdentity,
}

async fn resolve_new_session(
    transaction: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    metadata: &SessionMetadataRequest,
) -> Result<ResolvedSession, PlaybackError> {
    let starting_track = load_track_identity(transaction, metadata.starting_track_id).await?;
    let selection_title = match metadata.selection.kind {
        SelectionKind::Track => {
            if metadata.selection.id != metadata.starting_track_id {
                return Err(PlaybackError::BadRequest(
                    "a Track Session's selected Track must be its starting Track".to_string(),
                ));
            }
            starting_track.title.clone()
        }
        SelectionKind::Album => {
            let album_title =
                sqlx::query_scalar::<_, String>("SELECT title FROM albums WHERE id = ?")
                    .bind(metadata.selection.id)
                    .fetch_optional(&mut **transaction)
                    .await
                    .map_err(|error| internal(error, "failed to load selected Album"))?
                    .ok_or_else(|| {
                        PlaybackError::NotFound("selected Album not found".to_string())
                    })?;
            if starting_track.album_id != metadata.selection.id {
                return Err(PlaybackError::BadRequest(
                    "the starting Track does not belong to the selected Album".to_string(),
                ));
            }
            album_title
        }
        SelectionKind::Mix => {
            let mix = sqlx::query_as::<_, (String, String)>(
                "SELECT mix_type, theme FROM mixes WHERE id = ? AND user_id = ?",
            )
            .bind(metadata.selection.id)
            .bind(user_id)
            .fetch_optional(&mut **transaction)
            .await
            .map_err(|error| internal(error, "failed to load selected Mix"))?
            .ok_or_else(|| PlaybackError::NotFound("selected Mix not found".to_string()))?;
            let member = sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS(SELECT 1 FROM mix_tracks WHERE mix_id = ? AND track_id = ?)",
            )
            .bind(metadata.selection.id)
            .bind(metadata.starting_track_id)
            .fetch_one(&mut **transaction)
            .await
            .map_err(|error| internal(error, "failed to validate starting Mix Track"))?;
            if member != 1 {
                return Err(PlaybackError::BadRequest(
                    "the starting Track does not belong to the selected Mix".to_string(),
                ));
            }
            let kind = MixKind::from_str(&mix.0).ok_or_else(|| {
                invalid_data(format!(
                    "saved Mix {} has an unknown kind",
                    metadata.selection.id
                ))
            })?;
            format!("{} · {}", kind.label(), mix.1)
        }
    };
    Ok(ResolvedSession {
        selection_title,
        starting_track,
    })
}

/// Atomically store Session metadata and one qualifying Full Listen. There is
/// deliberately no operation that persists an empty Session.
pub async fn record_full_listen(
    pool: &SqlitePool,
    user_id: i64,
    session_id: &str,
    track_playback_id: &str,
    mut request: FullListenRequest,
) -> Result<RecordFullListenOutcome, PlaybackError> {
    validate_client_id(session_id, "session_id")?;
    validate_client_id(track_playback_id, "track_playback_id")?;
    request.normalize_and_validate()?;
    let metadata_hash = fingerprint("playback-session-metadata-v1", &request.session)?;
    let request_hash = fingerprint(
        "track-full-listen-request-v1",
        &(session_id, track_playback_id, &request),
    )?;

    let _write_guard = FULL_LISTEN_WRITE_LOCK.lock().await;
    let mut transaction = crate::db::begin_immediate(pool).await.map_err(|error| {
        PlaybackError::Internal(error.context("failed to begin Full Listen transaction"))
    })?;

    if let Some(existing) =
        load_full_listen_by_playback(&mut transaction, user_id, track_playback_id).await?
    {
        if existing.session_id == session_id && existing.request_hash == request_hash {
            let response = FullListenResponse::from_row(existing);
            transaction.commit().await.map_err(|error| {
                internal(error, "failed to finish idempotent Full Listen retry")
            })?;
            return Ok(RecordFullListenOutcome {
                created: false,
                full_listen: response,
            });
        }
        return Err(PlaybackError::Conflict(
            "track_playback_id already earned a Full Listen with different IDs or evidence"
                .to_string(),
        ));
    }

    let track = load_track_identity(&mut transaction, request.track_id).await?;
    if track_playback_id == request.session.starting_track_playback_id
        && track.id != request.session.starting_track_id
    {
        return Err(PlaybackError::Conflict(
            "the starting Track Playback ID must identify the Session's starting Track".to_string(),
        ));
    }
    validate_playback_id_reuse(
        &mut transaction,
        user_id,
        session_id,
        track_playback_id,
        &request,
    )
    .await?;

    let (duration_ms, duration_source) = if track.duration_ms > 0 {
        (track.duration_ms, "library")
    } else {
        (request.duration_ms, "client")
    };
    let threshold_ms = duration_ms / 2 + duration_ms % 2;
    if request.listened_ms < threshold_ms {
        return Err(PlaybackError::ThresholdNotMet(format!(
            "listened_ms must be at least {threshold_ms} for a {duration_ms} ms Track"
        )));
    }

    let existing_session = sqlx::query_as::<_, ExistingSession>(
        "SELECT metadata_hash FROM playback_sessions WHERE user_id = ? AND id = ?",
    )
    .bind(user_id)
    .bind(session_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| internal(error, "failed to load Playback Session"))?;

    if let Some(existing) = existing_session {
        if existing.metadata_hash != metadata_hash {
            return Err(PlaybackError::Conflict(
                "session_id is already stored with different manual selection or start metadata"
                    .to_string(),
            ));
        }
    } else {
        let resolved = resolve_new_session(&mut transaction, user_id, &request.session).await?;
        let (selected_track_id, selected_album_id, selected_mix_id) =
            match request.session.selection.kind {
                SelectionKind::Track => (Some(request.session.selection.id), None, None),
                SelectionKind::Album => (None, Some(request.session.selection.id), None),
                SelectionKind::Mix => (None, None, Some(request.session.selection.id)),
            };
        sqlx::query(
            "INSERT INTO playback_sessions ( \
                user_id, id, selection_kind, selected_track_id, selected_album_id, \
                selected_mix_id, selection_title, starting_track_id, \
                starting_track_playback_id, starting_track_title, \
                starting_track_artist_names, started_at, metadata_hash \
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(session_id)
        .bind(request.session.selection.kind.as_str())
        .bind(selected_track_id)
        .bind(selected_album_id)
        .bind(selected_mix_id)
        .bind(resolved.selection_title)
        .bind(resolved.starting_track.id)
        .bind(&request.session.starting_track_playback_id)
        .bind(resolved.starting_track.title)
        .bind(resolved.starting_track.artist_names)
        .bind(&request.session.started_at)
        .bind(metadata_hash)
        .execute(&mut *transaction)
        .await
        .map_err(|error| internal(error, "failed to store Playback Session"))?;
    }

    sqlx::query(
        "INSERT INTO track_full_listens ( \
            user_id, session_id, track_playback_id, track_id, album_id, media_file_id, \
            track_title, track_artist_names, album_title, media_file_path, \
            duration_ms, reported_duration_ms, duration_source, listened_ms, position_ms, \
            crossed_at, request_hash \
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(user_id)
    .bind(session_id)
    .bind(track_playback_id)
    .bind(track.id)
    .bind(track.album_id)
    .bind(track.media_file_id)
    .bind(track.title)
    .bind(track.artist_names)
    .bind(track.album_title)
    .bind(track.media_file_path)
    .bind(duration_ms)
    .bind(request.duration_ms)
    .bind(duration_source)
    .bind(request.listened_ms)
    .bind(request.position_ms)
    .bind(request.crossed_at)
    .bind(request_hash)
    .execute(&mut *transaction)
    .await
    .map_err(|error| internal(error, "failed to store Track Full Listen"))?;

    let stored = load_full_listen_by_playback(&mut transaction, user_id, track_playback_id)
        .await?
        .ok_or_else(|| invalid_data("stored Full Listen could not be reloaded"))?;
    up_next::invalidate_ranking_inputs_tx(&mut transaction)
        .await
        .map_err(|error| {
            PlaybackError::Internal(error.context("failed to invalidate prepared Up Next data"))
        })?;
    transaction
        .commit()
        .await
        .map_err(|error| internal(error, "failed to commit Full Listen"))?;
    Ok(RecordFullListenOutcome {
        created: true,
        full_listen: FullListenResponse::from_row(stored),
    })
}

#[derive(FromRow)]
struct PlaybackSessionRow {
    id: String,
    selection_kind: String,
    selected_track_id: Option<i64>,
    selected_album_id: Option<i64>,
    selected_mix_id: Option<i64>,
    selection_title: String,
    starting_track_id: i64,
    starting_track_playback_id: String,
    starting_track_title: String,
    starting_track_artist_names: String,
    started_at: String,
    created_at: String,
    latest_full_listen_at: String,
    latest_full_listen_id: i64,
    full_listen_count: i64,
    autoplay_full_listen_count: i64,
}

const SESSION_SELECT: &str = "SELECT ps.id, ps.selection_kind, ps.selected_track_id, \
    ps.selected_album_id, ps.selected_mix_id, ps.selection_title, ps.starting_track_id, \
    ps.starting_track_playback_id, ps.starting_track_title, ps.starting_track_artist_names, \
    ps.started_at, ps.created_at, \
    (SELECT fl.crossed_at FROM track_full_listens fl \
      WHERE fl.user_id = ps.user_id AND fl.session_id = ps.id \
      ORDER BY fl.crossed_at DESC, fl.id DESC LIMIT 1) AS latest_full_listen_at, \
    (SELECT fl.id FROM track_full_listens fl \
      WHERE fl.user_id = ps.user_id AND fl.session_id = ps.id \
      ORDER BY fl.crossed_at DESC, fl.id DESC LIMIT 1) AS latest_full_listen_id, \
    (SELECT COUNT(*) FROM track_full_listens fl \
      WHERE fl.user_id = ps.user_id AND fl.session_id = ps.id) AS full_listen_count, \
    (SELECT COUNT(*) FROM track_full_listens fl \
      WHERE fl.user_id = ps.user_id AND fl.session_id = ps.id \
        AND fl.track_playback_id <> ps.starting_track_playback_id) AS autoplay_full_listen_count \
    FROM playback_sessions ps ";

#[derive(Clone, Debug, Serialize)]
pub struct SessionSelection {
    pub kind: SelectionKind,
    pub id: i64,
    pub title: String,
    pub url: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct StartingTrack {
    pub id: i64,
    pub title: String,
    pub artist_names: String,
    pub url: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct PlaybackSessionResponse {
    pub id: String,
    pub selection: SessionSelection,
    pub starting_track: StartingTrack,
    pub starting_track_playback_id: String,
    pub started_at: String,
    pub created_at: String,
    pub latest_full_listen_at: String,
    pub full_listen_count: i64,
    pub autoplay_full_listen_count: i64,
    pub full_listens: Vec<FullListenResponse>,
}

impl PlaybackSessionResponse {
    pub fn started_at_display(&self) -> String {
        display_timestamp(&self.started_at)
    }

    pub fn latest_full_listen_at_display(&self) -> String {
        display_timestamp(&self.latest_full_listen_at)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PlaybackSessionsPage {
    pub sessions: Vec<PlaybackSessionResponse>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub limit: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct FullListensPage {
    pub full_listens: Vec<FullListenResponse>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub limit: i64,
}

#[derive(Clone, Debug)]
struct RecentCursor {
    full_listen_id: i64,
    crossed_at: String,
}

fn encode_recent_cursor(full_listen_id: i64) -> String {
    format!("v1.{full_listen_id}")
}

async fn decode_recent_cursor(
    pool: &SqlitePool,
    user_id: i64,
    value: &str,
) -> Result<RecentCursor, PlaybackError> {
    let full_listen_id = value
        .strip_prefix("v1.")
        .and_then(|id| id.parse::<i64>().ok())
        .filter(|id| *id > 0)
        .ok_or_else(|| PlaybackError::BadRequest("invalid pagination cursor".to_string()))?;
    let crossed_at = sqlx::query_scalar::<_, String>(
        "SELECT crossed_at FROM track_full_listens WHERE user_id = ? AND id = ?",
    )
    .bind(user_id)
    .bind(full_listen_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| internal(error, "failed to validate Recent pagination cursor"))?
    .ok_or_else(|| PlaybackError::BadRequest("invalid pagination cursor".to_string()))?;
    Ok(RecentCursor {
        full_listen_id,
        crossed_at,
    })
}

async fn session_response(
    pool: &SqlitePool,
    user_id: i64,
    row: PlaybackSessionRow,
) -> Result<PlaybackSessionResponse, PlaybackError> {
    let kind = SelectionKind::from_str(&row.selection_kind)
        .ok_or_else(|| invalid_data("stored Playback Session has an unknown selection kind"))?;
    let selection_id = match kind {
        SelectionKind::Track => row.selected_track_id,
        SelectionKind::Album => row.selected_album_id,
        SelectionKind::Mix => row.selected_mix_id,
    }
    .ok_or_else(|| invalid_data("stored Playback Session has no selected context ID"))?;
    let url = match kind {
        SelectionKind::Track => format!("/tracks/{selection_id}"),
        SelectionKind::Album => format!("/albums/{selection_id}"),
        SelectionKind::Mix => format!("/mixes/{selection_id}"),
    };
    let full_listens = load_session_full_listens(pool, user_id, &row.id).await?;
    Ok(PlaybackSessionResponse {
        id: row.id,
        selection: SessionSelection {
            kind,
            id: selection_id,
            title: row.selection_title,
            url,
        },
        starting_track: StartingTrack {
            id: row.starting_track_id,
            title: row.starting_track_title,
            artist_names: row.starting_track_artist_names,
            url: format!("/tracks/{}", row.starting_track_id),
        },
        starting_track_playback_id: row.starting_track_playback_id,
        started_at: row.started_at,
        created_at: row.created_at,
        latest_full_listen_at: row.latest_full_listen_at,
        full_listen_count: row.full_listen_count,
        autoplay_full_listen_count: row.autoplay_full_listen_count,
        full_listens,
    })
}

async fn load_session_full_listens(
    pool: &SqlitePool,
    user_id: i64,
    session_id: &str,
) -> Result<Vec<FullListenResponse>, PlaybackError> {
    let sql = format!(
        "{FULL_LISTEN_SELECT} WHERE fl.user_id = ? AND fl.session_id = ? \
         ORDER BY fl.crossed_at, fl.id"
    );
    let rows = sqlx::query_as::<_, FullListenRow>(&sql)
        .bind(user_id)
        .bind(session_id)
        .fetch_all(pool)
        .await
        .map_err(|error| internal(error, "failed to load Session Full Listens"))?;
    Ok(rows.into_iter().map(FullListenResponse::from_row).collect())
}

fn validate_limit(limit: i64) -> Result<(), PlaybackError> {
    if (1..=100).contains(&limit) {
        Ok(())
    } else {
        Err(PlaybackError::BadRequest(
            "limit must be an integer between 1 and 100".to_string(),
        ))
    }
}

/// Return one explicit keyset page of Recent Sessions. The cursor identifies
/// the last returned Full Listen; its timestamp and ID form the same ordering
/// key used by the query, so ties cannot duplicate or skip Sessions.
pub async fn recent_sessions(
    pool: &SqlitePool,
    user_id: i64,
    limit: i64,
    cursor: Option<&str>,
) -> Result<PlaybackSessionsPage, PlaybackError> {
    validate_limit(limit)?;
    let cursor = match cursor {
        Some(value) => Some(decode_recent_cursor(pool, user_id, value).await?),
        None => None,
    };
    let mut sql = format!(
        "WITH recent_sessions AS ({SESSION_SELECT} WHERE ps.user_id = ? AND EXISTS ( \
           SELECT 1 FROM track_full_listens fl \
           WHERE fl.user_id = ps.user_id AND fl.session_id = ps.id \
         )) SELECT * FROM recent_sessions"
    );
    if cursor.is_some() {
        sql.push_str(
            " WHERE (latest_full_listen_at < ? OR (latest_full_listen_at = ? \
             AND latest_full_listen_id < ?))",
        );
    }
    sql.push_str(" ORDER BY latest_full_listen_at DESC, latest_full_listen_id DESC LIMIT ?");
    let mut query = sqlx::query_as::<_, PlaybackSessionRow>(&sql).bind(user_id);
    if let Some(cursor) = &cursor {
        query = query
            .bind(&cursor.crossed_at)
            .bind(&cursor.crossed_at)
            .bind(cursor.full_listen_id);
    }
    let mut rows = query
        .bind(limit + 1)
        .fetch_all(pool)
        .await
        .map_err(|error| internal(error, "failed to query Recent Playback Sessions"))?;
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = if has_more {
        rows.last()
            .map(|row| encode_recent_cursor(row.latest_full_listen_id))
    } else {
        None
    };
    let mut sessions = Vec::with_capacity(rows.len());
    for row in rows {
        sessions.push(session_response(pool, user_id, row).await?);
    }
    Ok(PlaybackSessionsPage {
        sessions,
        next_cursor,
        has_more,
        limit,
    })
}

pub async fn recent_session(
    pool: &SqlitePool,
    user_id: i64,
    session_id: &str,
) -> Result<PlaybackSessionResponse, PlaybackError> {
    validate_client_id(session_id, "session_id")?;
    let sql = format!(
        "{SESSION_SELECT} WHERE ps.user_id = ? AND ps.id = ? AND EXISTS ( \
           SELECT 1 FROM track_full_listens fl \
           WHERE fl.user_id = ps.user_id AND fl.session_id = ps.id \
         )"
    );
    let row = sqlx::query_as::<_, PlaybackSessionRow>(&sql)
        .bind(user_id)
        .bind(session_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| internal(error, "failed to query Playback Session"))?
        .ok_or_else(|| PlaybackError::NotFound("Playback Session not found".to_string()))?;
    session_response(pool, user_id, row).await
}

pub async fn recent_full_listens(
    pool: &SqlitePool,
    user_id: i64,
    limit: i64,
    cursor: Option<&str>,
) -> Result<FullListensPage, PlaybackError> {
    validate_limit(limit)?;
    let cursor = match cursor {
        Some(value) => Some(decode_recent_cursor(pool, user_id, value).await?),
        None => None,
    };
    let mut sql = format!("{FULL_LISTEN_SELECT} WHERE fl.user_id = ?");
    if cursor.is_some() {
        sql.push_str(" AND (fl.crossed_at < ? OR (fl.crossed_at = ? AND fl.id < ?))");
    }
    sql.push_str(" ORDER BY fl.crossed_at DESC, fl.id DESC LIMIT ?");
    let mut query = sqlx::query_as::<_, FullListenRow>(&sql).bind(user_id);
    if let Some(cursor) = &cursor {
        query = query
            .bind(&cursor.crossed_at)
            .bind(&cursor.crossed_at)
            .bind(cursor.full_listen_id);
    }
    let mut rows = query
        .bind(limit + 1)
        .fetch_all(pool)
        .await
        .map_err(|error| internal(error, "failed to query Full Listens"))?;
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = if has_more {
        rows.last().map(|row| encode_recent_cursor(row.id))
    } else {
        None
    };
    Ok(FullListensPage {
        full_listens: rows.into_iter().map(FullListenResponse::from_row).collect(),
        next_cursor,
        has_more,
        limit,
    })
}

#[derive(Serialize)]
struct ListeningAggregate {
    full_listen_count: i64,
    first_full_listen_at: Option<String>,
    last_full_listen_at: Option<String>,
    listened_ms: i64,
}

#[derive(Serialize)]
pub struct TrackListeningStats {
    track_id: i64,
    #[serde(flatten)]
    aggregate: ListeningAggregate,
}

#[derive(Serialize)]
pub struct AlbumListeningStats {
    album_id: i64,
    #[serde(flatten)]
    aggregate: ListeningAggregate,
}

#[derive(FromRow)]
struct AggregateRow {
    full_listen_count: i64,
    first_full_listen_at: Option<String>,
    last_full_listen_at: Option<String>,
    listened_ms: i64,
}

impl From<AggregateRow> for ListeningAggregate {
    fn from(row: AggregateRow) -> Self {
        Self {
            full_listen_count: row.full_listen_count,
            first_full_listen_at: row.first_full_listen_at,
            last_full_listen_at: row.last_full_listen_at,
            listened_ms: row.listened_ms,
        }
    }
}

pub async fn track_listening_stats(
    pool: &SqlitePool,
    user_id: i64,
    track_id: i64,
) -> Result<TrackListeningStats, PlaybackError> {
    let exists = sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM tracks WHERE id = ?)")
        .bind(track_id)
        .fetch_one(pool)
        .await
        .map_err(|error| internal(error, "failed to check Track for listening stats"))?;
    if exists != 1 {
        return Err(PlaybackError::NotFound("Track not found".to_string()));
    }
    let aggregate = sqlx::query_as::<_, AggregateRow>(
        "SELECT COUNT(*) AS full_listen_count, MIN(crossed_at) AS first_full_listen_at, \
            MAX(crossed_at) AS last_full_listen_at, COALESCE(SUM(listened_ms), 0) AS listened_ms \
         FROM track_full_listens WHERE user_id = ? AND track_id = ?",
    )
    .bind(user_id)
    .bind(track_id)
    .fetch_one(pool)
    .await
    .map_err(|error| internal(error, "failed to derive Track listening stats"))?;
    Ok(TrackListeningStats {
        track_id,
        aggregate: aggregate.into(),
    })
}

pub async fn album_listening_stats(
    pool: &SqlitePool,
    user_id: i64,
    album_id: i64,
) -> Result<AlbumListeningStats, PlaybackError> {
    let exists = sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM albums WHERE id = ?)")
        .bind(album_id)
        .fetch_one(pool)
        .await
        .map_err(|error| internal(error, "failed to check Album for listening stats"))?;
    if exists != 1 {
        return Err(PlaybackError::NotFound("Album not found".to_string()));
    }
    let aggregate = sqlx::query_as::<_, AggregateRow>(
        "SELECT COUNT(*) AS full_listen_count, MIN(crossed_at) AS first_full_listen_at, \
            MAX(crossed_at) AS last_full_listen_at, COALESCE(SUM(listened_ms), 0) AS listened_ms \
         FROM track_full_listens WHERE user_id = ? AND album_id = ?",
    )
    .bind(user_id)
    .bind(album_id)
    .fetch_one(pool)
    .await
    .map_err(|error| internal(error, "failed to derive Album listening stats"))?;
    Ok(AlbumListeningStats {
        album_id,
        aggregate: aggregate.into(),
    })
}

#[derive(Serialize)]
pub struct MixPlayStats {
    mix_id: i64,
    mix_play_count: i64,
    first_mix_play_at: Option<String>,
    last_mix_play_at: Option<String>,
    listened_ms: i64,
}

pub async fn mix_play_stats(
    pool: &SqlitePool,
    user_id: i64,
    mix_id: i64,
) -> Result<MixPlayStats, PlaybackError> {
    let exists = sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS(SELECT 1 FROM mixes WHERE id = ? AND user_id = ?)",
    )
    .bind(mix_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .map_err(|error| internal(error, "failed to check Mix for Mix Play stats"))?;
    if exists != 1 {
        return Err(PlaybackError::NotFound("Mix not found".to_string()));
    }
    let row = sqlx::query_as::<_, (i64, Option<String>, Option<String>, i64)>(
        "SELECT COUNT(*), MIN(fl.crossed_at), MAX(fl.crossed_at), \
            COALESCE(SUM(fl.listened_ms), 0) \
         FROM track_full_listens fl \
         JOIN playback_sessions ps ON ps.user_id = fl.user_id AND ps.id = fl.session_id \
         JOIN mix_tracks mt ON mt.mix_id = ps.selected_mix_id AND mt.track_id = fl.track_id \
         WHERE fl.user_id = ? AND ps.selection_kind = 'mix' AND ps.selected_mix_id = ?",
    )
    .bind(user_id)
    .bind(mix_id)
    .fetch_one(pool)
    .await
    .map_err(|error| internal(error, "failed to derive Mix Play stats"))?;
    Ok(MixPlayStats {
        mix_id,
        mix_play_count: row.0,
        first_mix_play_at: row.1,
        last_mix_play_at: row.2,
        listened_ms: row.3,
    })
}

#[cfg(test)]
mod tests {
    use super::{display_timestamp, normalize_timestamp, validate_client_id};

    #[test]
    fn client_ids_and_timestamps_have_a_stable_contract() {
        assert!(validate_client_id("01JYZ7M4E6M4F8Y3N7Y6Z6Q7XK", "session_id").is_ok());
        assert!(validate_client_id("bad/id", "session_id").is_err());
        assert!(validate_client_id("", "session_id").is_err());
        assert_eq!(
            normalize_timestamp("2026-12-25T12:00:00+01:00", "crossed_at").unwrap(),
            "2026-12-25T11:00:00.000Z"
        );
        assert!(normalize_timestamp("yesterday", "crossed_at").is_err());
    }

    #[test]
    fn display_timestamps_are_human_readable() {
        let exact = "2026-12-25T12:00:00.000Z";
        let display = display_timestamp(exact);
        assert_ne!(display, exact);
        assert!(!display.contains('T'));
        assert!(display.contains("2026"));
    }
}
