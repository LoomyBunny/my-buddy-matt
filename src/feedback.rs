use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Display, Formatter};
use std::sync::Arc;

use askama::Template;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::{Form, Json};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, Sqlite, SqliteConnection, SqlitePool, Transaction};

use crate::metadata_coverage::corrections;
use crate::mixes::MixCache;
use crate::up_next;

pub(crate) const MAX_RANKING_INPUT_ATTEMPTS: usize = 3;

pub const FEEDBACK_SCHEMA_VERSION: i64 = 1;
pub const FEEDBACK_RANKER_VERSION: &str = "explicit-feedback-v1";
pub const DIRECT_LIKE_BOOST: f64 = 0.50;
pub const ARTIST_LIKE_BOOST_PER_TRACK: f64 = 0.10;
pub const ARTIST_LIKE_BOOST_CAP: f64 = 0.20;
pub const GENRE_LIKE_BOOST_PER_TRACK: f64 = 0.05;
pub const GENRE_LIKE_BOOST_CAP: f64 = 0.10;

/// SQL predicate shared by Mix fill and prepared Up Next candidate ordering.
/// The query must expose `t` as the Track alias and bind one User ID for `?`.
/// Credited Artists take precedence; Album Artist is the fallback only when a
/// Track has no track_artists rows, matching MixTrack's display relations.
pub(crate) const ELIGIBLE_TRACK_SQL: &str = "NOT EXISTS (\
    SELECT 1 FROM recommendation_feedback feedback \
    WHERE feedback.user_id = ? AND (\
        (feedback.track_id = t.id AND feedback.signal IN ('dislike', 'not_interested'))\
        OR (feedback.signal = 'exclude_artist' AND (\
            EXISTS (\
                SELECT 1 FROM track_artists ta \
                WHERE ta.track_id = t.id AND ta.artist_id = feedback.artist_id\
            )\
            OR (\
                NOT EXISTS (SELECT 1 FROM track_artists ta WHERE ta.track_id = t.id)\
                AND feedback.artist_id = (\
                    SELECT a.album_artist_id FROM albums a WHERE a.id = t.album_id\
                )\
            )\
        ))\
    )\
)";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackSignal {
    Like,
    Dislike,
    NotInterested,
    ExcludeArtist,
}

impl FeedbackSignal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Like => "like",
            Self::Dislike => "dislike",
            Self::NotInterested => "not_interested",
            Self::ExcludeArtist => "exclude_artist",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "like" | "more-like-this" | "more_like_this" => Some(Self::Like),
            "dislike" | "less-like-this" | "less_like_this" => Some(Self::Dislike),
            "not_interested" | "not-interested" => Some(Self::NotInterested),
            "exclude_artist" | "exclude-artist" => Some(Self::ExcludeArtist),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct FeedbackProfile {
    pub liked_track_ids: BTreeSet<i64>,
    pub negative_track_ids: BTreeSet<i64>,
    pub excluded_artist_ids: BTreeSet<i64>,
    /// Number of distinct liked Tracks contributing each Artist/genre affinity.
    pub liked_artist_counts: BTreeMap<i64, u64>,
    pub liked_genre_counts: BTreeMap<String, u64>,
}

impl FeedbackProfile {
    pub fn is_empty(&self) -> bool {
        self.liked_track_ids.is_empty()
            && self.negative_track_ids.is_empty()
            && self.excluded_artist_ids.is_empty()
            && self.liked_artist_counts.is_empty()
            && self.liked_genre_counts.is_empty()
    }

    pub fn has_positive(&self) -> bool {
        !self.liked_track_ids.is_empty()
    }

    pub fn allows(&self, track_id: i64, artist_ids: &[i64]) -> bool {
        !self.negative_track_ids.contains(&track_id)
            && !artist_ids
                .iter()
                .any(|artist_id| self.excluded_artist_ids.contains(artist_id))
    }

    /// Return a deterministic additive base-score affinity boost.
    ///
    /// A directly liked Track receives +0.50. Every other Track receives up to
    /// +0.20 for Artists shared with distinct liked Tracks (+0.10 each) and up
    /// to +0.10 for normalized genres shared with distinct liked Tracks
    /// (+0.05 each). Missing Artist/genre metadata contributes nothing, never
    /// a penalty. Active negative signals are exclusions, not score penalties.
    pub fn affinity_boost(&self, track_id: i64, artist_ids: &[i64], genres: &[String]) -> f64 {
        if self.liked_track_ids.contains(&track_id) {
            return DIRECT_LIKE_BOOST;
        }
        let artist_count = artist_ids
            .iter()
            .filter_map(|artist_id| self.liked_artist_counts.get(artist_id))
            .max()
            .copied()
            .unwrap_or(0);
        let genre_count = genres
            .iter()
            .filter_map(|genre| self.liked_genre_counts.get(genre))
            .max()
            .copied()
            .unwrap_or(0);
        (artist_count as f64 * ARTIST_LIKE_BOOST_PER_TRACK).min(ARTIST_LIKE_BOOST_CAP)
            + (genre_count as f64 * GENRE_LIKE_BOOST_PER_TRACK).min(GENRE_LIKE_BOOST_CAP)
    }

    /// A stable content key for Mix caching and prepared-run provenance.
    /// Timestamps and row IDs deliberately do not affect ranking inputs.
    pub fn fingerprint(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("FeedbackProfile serialization cannot fail");
        let mut hasher = Sha256::new();
        hasher.update(b"my-buddy-matt/recommendation-feedback/v1\0");
        hasher.update(bytes);
        format!("{:x}", hasher.finalize())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, FromRow)]
pub struct FeedbackRecord {
    pub id: i64,
    pub user_id: i64,
    pub track_id: Option<i64>,
    pub artist_id: Option<i64>,
    pub source_track_id: Option<i64>,
    pub anchor_track_id: Option<i64>,
    pub signal: String,
    pub context: String,
    pub schema_version: i64,
    pub ranker_version: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct FeedbackOutcome {
    pub changed: bool,
    pub feedback: Option<FeedbackRecord>,
    /// The server-observed value before a change, used only to render an
    /// accurate Undo form. This deliberately stays out of the JSON API.
    #[serde(skip)]
    pub previous_feedback: Option<FeedbackRecord>,
}

#[derive(Debug)]
pub enum FeedbackError {
    Invalid(String),
    NotFound(String),
    Internal(anyhow::Error),
}

impl Display for FeedbackError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::NotFound(message) => formatter.write_str(message),
            Self::Internal(error) => write!(formatter, "{error:#}"),
        }
    }
}

impl std::error::Error for FeedbackError {}

fn invalid(message: impl Into<String>) -> FeedbackError {
    FeedbackError::Invalid(message.into())
}

fn internal<E>(error: E, context: &'static str) -> FeedbackError
where
    E: std::error::Error + Send + Sync + 'static,
{
    FeedbackError::Internal(anyhow::Error::new(error).context(context))
}

fn internal_anyhow(error: anyhow::Error, context: &'static str) -> FeedbackError {
    FeedbackError::Internal(error.context(context))
}

const FEEDBACK_COLUMNS: &str = "id, user_id, track_id, artist_id, source_track_id, \
    anchor_track_id, signal, context, schema_version, ranker_version, created_at, updated_at";

#[derive(Clone, Copy)]
enum Target {
    Track(i64),
    Artist(i64),
}

impl Target {
    fn id(self) -> i64 {
        match self {
            Self::Track(id) | Self::Artist(id) => id,
        }
    }

    fn track_id(self) -> Option<i64> {
        match self {
            Self::Track(id) => Some(id),
            Self::Artist(_) => None,
        }
    }

    fn artist_id(self) -> Option<i64> {
        match self {
            Self::Track(_) => None,
            Self::Artist(id) => Some(id),
        }
    }
}

fn normalize_context(context: Option<&str>) -> Result<String, FeedbackError> {
    let context = context.unwrap_or("api").trim();
    if context.is_empty() || context.len() > 128 || context.chars().any(char::is_control) {
        return Err(invalid("context must contain 1-128 non-control characters"));
    }
    Ok(context.to_string())
}

fn validate_id(id: i64, name: &str) -> Result<(), FeedbackError> {
    if id <= 0 {
        Err(invalid(format!("{name} must be a positive integer")))
    } else {
        Ok(())
    }
}

async fn validate_write_input(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    target: Target,
    source_track_id: Option<i64>,
    anchor_track_id: Option<i64>,
) -> Result<(), FeedbackError> {
    validate_id(user_id, "user_id")?;
    validate_id(target.id(), "feedback target ID")?;
    if let Some(id) = source_track_id {
        validate_id(id, "source_track_id")?;
    }
    if let Some(id) = anchor_track_id {
        validate_id(id, "anchor_track_id")?;
    }
    let user_exists =
        sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM users WHERE id = ?)")
            .bind(user_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(|error| internal(error, "failed to validate feedback User"))?;
    if user_exists != 1 {
        return Err(FeedbackError::NotFound("User not found".to_string()));
    }
    let target_exists = match target {
        Target::Track(id) => {
            sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM tracks WHERE id = ?)")
                .bind(id)
                .fetch_one(&mut **tx)
                .await
                .map_err(|error| internal(error, "failed to validate feedback Track"))?
        }
        Target::Artist(id) => {
            sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM artists WHERE id = ?)")
                .bind(id)
                .fetch_one(&mut **tx)
                .await
                .map_err(|error| internal(error, "failed to validate feedback Artist"))?
        }
    };
    if target_exists != 1 {
        return Err(FeedbackError::NotFound(
            "feedback target not found".to_string(),
        ));
    }
    for (id, label) in [
        (source_track_id, "source Track"),
        (anchor_track_id, "anchor Track"),
    ] {
        if let Some(id) = id {
            let exists =
                sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM tracks WHERE id = ?)")
                    .bind(id)
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(|error| {
                        internal(error, "failed to validate feedback Track context")
                    })?;
            if exists != 1 {
                return Err(FeedbackError::NotFound(format!("{label} not found")));
            }
        }
    }
    Ok(())
}

async fn load_target_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    target: Target,
) -> Result<Option<FeedbackRecord>, FeedbackError> {
    let sql = match target {
        Target::Track(_) => format!(
            "SELECT {FEEDBACK_COLUMNS} FROM recommendation_feedback \
             WHERE user_id = ? AND track_id = ?"
        ),
        Target::Artist(_) => format!(
            "SELECT {FEEDBACK_COLUMNS} FROM recommendation_feedback \
             WHERE user_id = ? AND artist_id = ?"
        ),
    };
    sqlx::query_as::<_, FeedbackRecord>(&sql)
        .bind(user_id)
        .bind(target.id())
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| internal(error, "failed to load existing recommendation feedback"))
}

async fn load_by_id_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    id: i64,
) -> Result<FeedbackRecord, FeedbackError> {
    let sql = format!(
        "SELECT {FEEDBACK_COLUMNS} FROM recommendation_feedback WHERE user_id = ? AND id = ?"
    );
    sqlx::query_as::<_, FeedbackRecord>(&sql)
        .bind(user_id)
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| internal(error, "failed to reload recommendation feedback"))
}

async fn invalidate_affected_ranking_inputs_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
) -> Result<(), FeedbackError> {
    // up_next_state intentionally has one current run. Lists belonging to a
    // different User are already stale, so their feedback must not invalidate
    // the active owner's prepared inputs. With no current run, advancing the
    // revision is harmless and preserves the existing write provenance contract.
    let current_owner = sqlx::query_scalar::<_, Option<i64>>(
        "SELECT r.user_id FROM up_next_state s \
         LEFT JOIN up_next_runs r ON r.id = s.current_run_id WHERE s.id = 1",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| internal(error, "failed to load prepared Up Next owner"))?;
    if current_owner.is_some_and(|owner| owner != user_id) {
        return Ok(());
    }
    up_next::invalidate_ranking_inputs_tx(tx)
        .await
        .map_err(|error| {
            internal_anyhow(error, "failed to invalidate prepared Up Next for feedback")
        })
}

#[allow(clippy::too_many_arguments)]
async fn set_target_feedback(
    pool: &SqlitePool,
    cache: &MixCache,
    user_id: i64,
    target: Target,
    signal: FeedbackSignal,
    context: Option<&str>,
    source_track_id: Option<i64>,
    anchor_track_id: Option<i64>,
) -> Result<FeedbackOutcome, FeedbackError> {
    if matches!(
        (target, signal),
        (Target::Track(_), FeedbackSignal::ExcludeArtist)
            | (
                Target::Artist(_),
                FeedbackSignal::Like | FeedbackSignal::Dislike | FeedbackSignal::NotInterested
            )
    ) {
        return Err(invalid("feedback signal and target type do not match"));
    }
    let context = normalize_context(context)?;
    let mut tx = crate::db::begin_immediate(pool)
        .await
        .map_err(|error| internal_anyhow(error, "failed to begin recommendation feedback write"))?;
    validate_write_input(&mut tx, user_id, target, source_track_id, anchor_track_id).await?;
    let existing = load_target_tx(&mut tx, user_id, target).await?;
    if let Some(existing) = existing.as_ref()
        && existing.signal == signal.as_str()
    {
        tx.commit()
            .await
            .map_err(|error| internal(error, "failed to finish idempotent feedback retry"))?;
        return Ok(FeedbackOutcome {
            changed: false,
            feedback: Some(existing.clone()),
            previous_feedback: None,
        });
    }

    let previous_feedback = existing.clone();
    let id = if let Some(existing) = existing {
        sqlx::query(
            "UPDATE recommendation_feedback SET \
                signal = ?, context = ?, source_track_id = ?, anchor_track_id = ?, \
                schema_version = ?, ranker_version = ?, \
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ? AND user_id = ?",
        )
        .bind(signal.as_str())
        .bind(&context)
        .bind(source_track_id)
        .bind(anchor_track_id)
        .bind(FEEDBACK_SCHEMA_VERSION)
        .bind(FEEDBACK_RANKER_VERSION)
        .bind(existing.id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| internal(error, "failed to change recommendation feedback"))?;
        existing.id
    } else {
        sqlx::query(
            "INSERT INTO recommendation_feedback (\
                user_id, track_id, artist_id, source_track_id, anchor_track_id, \
                signal, context, schema_version, ranker_version\
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(target.track_id())
        .bind(target.artist_id())
        .bind(source_track_id)
        .bind(anchor_track_id)
        .bind(signal.as_str())
        .bind(&context)
        .bind(FEEDBACK_SCHEMA_VERSION)
        .bind(FEEDBACK_RANKER_VERSION)
        .execute(&mut *tx)
        .await
        .map_err(|error| internal(error, "failed to store recommendation feedback"))?
        .last_insert_rowid()
    };
    let record = load_by_id_tx(&mut tx, user_id, id).await?;
    invalidate_affected_ranking_inputs_tx(&mut tx, user_id).await?;
    tx.commit()
        .await
        .map_err(|error| internal(error, "failed to commit recommendation feedback"))?;
    cache.invalidate_user(user_id);
    Ok(FeedbackOutcome {
        changed: true,
        feedback: Some(record),
        previous_feedback,
    })
}

async fn retract_target_feedback(
    pool: &SqlitePool,
    cache: &MixCache,
    user_id: i64,
    target: Target,
) -> Result<FeedbackOutcome, FeedbackError> {
    let mut tx = crate::db::begin_immediate(pool)
        .await
        .map_err(|error| internal_anyhow(error, "failed to begin feedback retraction"))?;
    validate_write_input(&mut tx, user_id, target, None, None).await?;
    let Some(existing) = load_target_tx(&mut tx, user_id, target).await? else {
        tx.commit()
            .await
            .map_err(|error| internal(error, "failed to finish empty feedback retraction"))?;
        return Ok(FeedbackOutcome {
            changed: false,
            feedback: None,
            previous_feedback: None,
        });
    };
    sqlx::query("DELETE FROM recommendation_feedback WHERE id = ? AND user_id = ?")
        .bind(existing.id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| internal(error, "failed to retract recommendation feedback"))?;
    invalidate_affected_ranking_inputs_tx(&mut tx, user_id).await?;
    tx.commit()
        .await
        .map_err(|error| internal(error, "failed to commit feedback retraction"))?;
    cache.invalidate_user(user_id);
    Ok(FeedbackOutcome {
        changed: true,
        feedback: None,
        previous_feedback: Some(existing),
    })
}

pub async fn set_track_feedback(
    pool: &SqlitePool,
    cache: &MixCache,
    user_id: i64,
    track_id: i64,
    signal: FeedbackSignal,
    context: Option<&str>,
    anchor_track_id: Option<i64>,
) -> Result<FeedbackOutcome, FeedbackError> {
    set_target_feedback(
        pool,
        cache,
        user_id,
        Target::Track(track_id),
        signal,
        context,
        None,
        anchor_track_id,
    )
    .await
}

pub async fn set_artist_exclusion(
    pool: &SqlitePool,
    cache: &MixCache,
    user_id: i64,
    artist_id: i64,
    source_track_id: Option<i64>,
    context: Option<&str>,
    anchor_track_id: Option<i64>,
) -> Result<FeedbackOutcome, FeedbackError> {
    set_target_feedback(
        pool,
        cache,
        user_id,
        Target::Artist(artist_id),
        FeedbackSignal::ExcludeArtist,
        context,
        source_track_id,
        anchor_track_id,
    )
    .await
}

pub async fn retract_track_feedback(
    pool: &SqlitePool,
    cache: &MixCache,
    user_id: i64,
    track_id: i64,
) -> Result<FeedbackOutcome, FeedbackError> {
    retract_target_feedback(pool, cache, user_id, Target::Track(track_id)).await
}

pub async fn retract_artist_feedback(
    pool: &SqlitePool,
    cache: &MixCache,
    user_id: i64,
    artist_id: i64,
) -> Result<FeedbackOutcome, FeedbackError> {
    retract_target_feedback(pool, cache, user_id, Target::Artist(artist_id)).await
}

pub async fn track_feedback(
    pool: &SqlitePool,
    user_id: i64,
    track_id: i64,
) -> Result<Option<FeedbackRecord>, FeedbackError> {
    let sql = format!(
        "SELECT {FEEDBACK_COLUMNS} FROM recommendation_feedback \
         WHERE user_id = ? AND track_id = ?"
    );
    sqlx::query_as::<_, FeedbackRecord>(&sql)
        .bind(user_id)
        .bind(track_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| internal(error, "failed to load Track feedback"))
}

pub async fn artist_feedback(
    pool: &SqlitePool,
    user_id: i64,
    artist_id: i64,
) -> Result<Option<FeedbackRecord>, FeedbackError> {
    let sql = format!(
        "SELECT {FEEDBACK_COLUMNS} FROM recommendation_feedback \
         WHERE user_id = ? AND artist_id = ?"
    );
    sqlx::query_as::<_, FeedbackRecord>(&sql)
        .bind(user_id)
        .bind(artist_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| internal(error, "failed to load Artist feedback"))
}

async fn load_profile_conn(
    connection: &mut SqliteConnection,
    user_id: i64,
) -> Result<FeedbackProfile, FeedbackError> {
    let rows = sqlx::query_as::<_, (Option<i64>, Option<i64>, String)>(
        "SELECT track_id, artist_id, signal FROM recommendation_feedback \
         WHERE user_id = ? ORDER BY signal, track_id, artist_id, id",
    )
    .bind(user_id)
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| internal(error, "failed to load recommendation feedback profile"))?;
    let mut profile = FeedbackProfile::default();
    for (track_id, artist_id, signal) in rows {
        match signal.as_str() {
            "like" => {
                if let Some(track_id) = track_id {
                    profile.liked_track_ids.insert(track_id);
                }
            }
            "dislike" | "not_interested" => {
                if let Some(track_id) = track_id {
                    profile.negative_track_ids.insert(track_id);
                }
            }
            "exclude_artist" => {
                if let Some(artist_id) = artist_id {
                    profile.excluded_artist_ids.insert(artist_id);
                }
            }
            _ => {
                return Err(FeedbackError::Internal(anyhow::anyhow!(
                    "stored recommendation feedback has an unknown signal"
                )));
            }
        }
    }
    if profile.liked_track_ids.is_empty() {
        return Ok(profile);
    }

    let artist_rows = sqlx::query_as::<_, (i64, Option<i64>, i64)>(
        "SELECT f.track_id, ta.artist_id, a.album_artist_id \
         FROM recommendation_feedback f \
         JOIN tracks t ON t.id = f.track_id \
         JOIN albums a ON a.id = t.album_id \
         LEFT JOIN track_artists ta ON ta.track_id = f.track_id \
         WHERE f.user_id = ? AND f.signal = 'like' \
         ORDER BY f.track_id, ta.position, ta.artist_id",
    )
    .bind(user_id)
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| internal(error, "failed to load liked Track Artists"))?;
    let mut artists_by_track = profile
        .liked_track_ids
        .iter()
        .map(|track_id| (*track_id, BTreeSet::new()))
        .collect::<BTreeMap<_, _>>();
    let mut album_artists = BTreeMap::new();
    for (track_id, artist_id, album_artist_id) in artist_rows {
        if let Some(artist_id) = artist_id {
            artists_by_track
                .entry(track_id)
                .or_default()
                .insert(artist_id);
        }
        album_artists.insert(track_id, album_artist_id);
    }
    for (track_id, album_artist_id) in album_artists {
        let artists = artists_by_track.entry(track_id).or_default();
        if artists.is_empty() {
            artists.insert(album_artist_id);
        }
    }
    for artists in artists_by_track.values() {
        for artist_id in artists {
            *profile.liked_artist_counts.entry(*artist_id).or_default() += 1;
        }
    }

    let liked_track_ids = profile.liked_track_ids.iter().copied().collect::<Vec<_>>();
    let effective_genres =
        corrections::effective_genres_conn(connection, user_id, &liked_track_ids)
            .await
            .map_err(|error| {
                internal_anyhow(error, "failed to load corrected liked Track genres")
            })?;
    for genres in effective_genres.values() {
        // The policy returns a set per Track; collect defensively so each
        // effective genre contributes at most once per liked Track.
        for genre in genres.iter().collect::<BTreeSet<_>>() {
            *profile.liked_genre_counts.entry(genre.clone()).or_default() += 1;
        }
    }
    Ok(profile)
}

/// Load a consistent feedback profile through a pool-owned read snapshot.
pub async fn load_profile(
    pool: &SqlitePool,
    user_id: i64,
) -> Result<FeedbackProfile, FeedbackError> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| internal(error, "failed to begin feedback profile snapshot"))?;
    let profile = load_profile_conn(&mut tx, user_id).await?;
    tx.commit()
        .await
        .map_err(|error| internal(error, "failed to finish feedback profile snapshot"))?;
    Ok(profile)
}

/// Load a feedback profile in the caller's transaction for owner fencing.
pub async fn load_profile_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
) -> Result<FeedbackProfile, FeedbackError> {
    load_profile_conn(tx, user_id).await
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FeedbackRequest {
    pub track_id: Option<i64>,
    pub artist_id: Option<i64>,
    pub source_track_id: Option<i64>,
    pub anchor_track_id: Option<i64>,
    pub context: Option<String>,
    pub signal: String,
    pub return_to: Option<String>,
    /// Opt in to the small HTMX Track-feedback response. Ordinary form posts
    /// and existing JSON clients retain their original behavior.
    pub fragment: Option<String>,
    /// The Track whose controls are being replaced, independent of the action
    /// target. In particular, an Artist exclusion sourced from Track S can be
    /// allowed or undone while Track T is being viewed.
    #[serde(skip_serializing)]
    pub view_track_id: Option<i64>,
    /// Current view context used for subsequently rendered controls. This is
    /// deliberately separate from `context`, which restores the action target's
    /// previous signal context during Undo.
    #[serde(skip_serializing)]
    pub view_context: Option<String>,
}

#[derive(Clone, Debug)]
pub struct FeedbackArtistView {
    pub id: i64,
    pub name: String,
    pub excluded: bool,
}

#[derive(Clone, Debug)]
pub struct FeedbackNotice {
    pub message: String,
    pub undo: Option<FeedbackRequest>,
}

#[derive(Clone, Debug)]
pub struct FeedbackView {
    pub track_id: i64,
    pub context: String,
    pub return_to: String,
    /// Stable ASCII identity for this exact Track/context/return-path view.
    /// HTMX integration can fence a response against the container that made
    /// the request, even when a later page reuses the same numeric Track ID.
    pub identity: String,
    pub track_signal: Option<String>,
    pub artists: Vec<FeedbackArtistView>,
    pub notice: Option<FeedbackNotice>,
}

impl FeedbackView {
    pub fn is_liked(&self) -> bool {
        self.track_signal.as_deref() == Some("like")
    }

    pub fn is_disliked(&self) -> bool {
        self.track_signal.as_deref() == Some("dislike")
    }

    pub fn is_not_interested(&self) -> bool {
        self.track_signal.as_deref() == Some("not_interested")
    }

    pub fn has_track_feedback(&self) -> bool {
        self.track_signal.is_some()
    }

    pub fn track_state_label(&self) -> &str {
        match self.track_signal.as_deref() {
            Some("like") => "Liked",
            Some("dislike") => "Disliked",
            Some("not_interested") => "Not interested",
            Some(_) => "Feedback saved",
            None => "No Track feedback",
        }
    }

    pub fn state(&self) -> &str {
        if self.notice.is_some() {
            "success"
        } else {
            "idle"
        }
    }
}

#[derive(Template)]
#[template(path = "feedback_fragment.html")]
struct FeedbackFragmentTemplate {
    feedback: FeedbackView,
}

#[derive(sqlx::FromRow)]
struct FeedbackArtistRow {
    id: i64,
    name: String,
}

fn feedback_view_identity(track_id: i64, context: &str, return_to: &str) -> String {
    let view = serde_json::to_vec(&(track_id, context, return_to))
        .expect("Feedback view identity serialization cannot fail");
    let mut hasher = Sha256::new();
    hasher.update(b"my-buddy-matt/feedback-view/v1\0");
    hasher.update(view);
    format!("track-{}-{:x}", track_id, hasher.finalize())
}

/// Load all state needed by the compact Track controls. Artist exclusions are
/// read by Artist ID, not by their original source Track, because an exclusion
/// applies to that Artist across future candidates.
pub async fn load_track_view(
    pool: &SqlitePool,
    user_id: i64,
    track_id: i64,
    context: &str,
    return_to: &str,
) -> Result<FeedbackView, FeedbackError> {
    validate_id(track_id, "track_id")?;
    let context = normalize_context(Some(context))?;
    let return_to = safe_return_to(Some(return_to))?;
    let album_artist = sqlx::query_as::<_, FeedbackArtistRow>(
        "SELECT ar.id, ar.name FROM tracks t \
         JOIN albums a ON a.id = t.album_id \
         JOIN artists ar ON ar.id = a.album_artist_id WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| internal(error, "failed to load feedback Track Artist"))?
    .ok_or_else(|| FeedbackError::NotFound("source Track not found".to_string()))?;
    let credited_artists = sqlx::query_as::<_, FeedbackArtistRow>(
        "SELECT ar.id, ar.name FROM track_artists ta \
         JOIN artists ar ON ar.id = ta.artist_id \
         WHERE ta.track_id = ? ORDER BY ta.position, ar.name, ar.id",
    )
    .bind(track_id)
    .fetch_all(pool)
    .await
    .map_err(|error| internal(error, "failed to load feedback Artist credits"))?;
    let artist_rows = if credited_artists.is_empty() {
        vec![album_artist]
    } else {
        credited_artists
    };
    let track_signal = track_feedback(pool, user_id, track_id)
        .await?
        .map(|record| record.signal);
    let mut artists = Vec::with_capacity(artist_rows.len());
    for artist in artist_rows {
        let excluded = artist_feedback(pool, user_id, artist.id)
            .await?
            .is_some_and(|record| record.signal == "exclude_artist");
        artists.push(FeedbackArtistView {
            id: artist.id,
            name: artist.name,
            excluded,
        });
    }
    let identity = feedback_view_identity(track_id, &context, &return_to);
    Ok(FeedbackView {
        track_id,
        context,
        return_to,
        identity,
        track_signal,
        artists,
        notice: None,
    })
}

async fn primary_artist_for_track(pool: &SqlitePool, track_id: i64) -> Result<i64, FeedbackError> {
    validate_id(track_id, "source_track_id")?;
    sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(\
            (SELECT ta.artist_id FROM track_artists ta \
             JOIN artists ar ON ar.id = ta.artist_id \
             WHERE ta.track_id = t.id \
             ORDER BY ta.position, ar.name, ta.artist_id LIMIT 1),\
            a.album_artist_id\
         ) FROM tracks t JOIN albums a ON a.id = t.album_id WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| internal(error, "failed to resolve feedback Artist"))?
    .ok_or_else(|| FeedbackError::NotFound("source Track not found".to_string()))
}

pub async fn apply_request(
    pool: &SqlitePool,
    cache: &MixCache,
    user_id: i64,
    request: &FeedbackRequest,
) -> Result<FeedbackOutcome, FeedbackError> {
    let signal = request.signal.trim();
    if signal == "retract" || signal == "clear" {
        if let Some(track_id) = request.track_id {
            return retract_track_feedback(pool, cache, user_id, track_id).await;
        }
        let artist_id = match request.artist_id {
            Some(artist_id) => artist_id,
            None => {
                primary_artist_for_track(
                    pool,
                    request.source_track_id.ok_or_else(|| {
                        invalid("retraction requires track_id, artist_id, or source_track_id")
                    })?,
                )
                .await?
            }
        };
        return retract_artist_feedback(pool, cache, user_id, artist_id).await;
    }
    let signal = FeedbackSignal::parse(signal)
        .ok_or_else(|| invalid("unknown recommendation feedback signal"))?;
    match signal {
        FeedbackSignal::ExcludeArtist => {
            let artist_id = match request.artist_id {
                Some(artist_id) => artist_id,
                None => {
                    primary_artist_for_track(
                        pool,
                        request
                            .source_track_id
                            .or(request.track_id)
                            .ok_or_else(|| {
                                invalid("exclude_artist requires artist_id or a source Track")
                            })?,
                    )
                    .await?
                }
            };
            set_artist_exclusion(
                pool,
                cache,
                user_id,
                artist_id,
                request.source_track_id.or(request.track_id),
                request.context.as_deref(),
                request.anchor_track_id,
            )
            .await
        }
        FeedbackSignal::Like | FeedbackSignal::Dislike | FeedbackSignal::NotInterested => {
            let track_id = request
                .track_id
                .ok_or_else(|| invalid("Track feedback requires track_id"))?;
            set_track_feedback(
                pool,
                cache,
                user_id,
                track_id,
                signal,
                request.context.as_deref(),
                request.anchor_track_id,
            )
            .await
        }
    }
}

fn safe_return_to(value: Option<&str>) -> Result<String, FeedbackError> {
    let value = value.unwrap_or("/mixes");
    if value.is_empty()
        || value.len() > 512
        || !value.starts_with('/')
        || value.starts_with("//")
        || value.contains('\\')
        || !value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(invalid("return_to must be a local absolute path"));
    }
    Ok(value.to_string())
}

async fn host_id(pool: &SqlitePool) -> Result<i64, FeedbackError> {
    sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = ? LIMIT 1")
        .bind(crate::db::HOST_ROLE)
        .fetch_one(pool)
        .await
        .map_err(|error| internal(error, "failed to load Host User for feedback"))
}

pub fn error_response(error: FeedbackError) -> Response {
    let (status, code, message) = match error {
        FeedbackError::Invalid(message) => (StatusCode::BAD_REQUEST, "invalid_request", message),
        FeedbackError::NotFound(message) => (StatusCode::NOT_FOUND, "not_found", message),
        FeedbackError::Internal(error) => {
            tracing::error!(%error, "recommendation feedback request failed");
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

/// JSON handler for POST /api/feedback. The integrating router supplies the
/// existing AppState; the User is always resolved server-side as the Host.
pub async fn submit_json(
    State(state): State<Arc<crate::routes::AppState>>,
    Json(request): Json<FeedbackRequest>,
) -> Result<Json<FeedbackOutcome>, Response> {
    let user_id = host_id(&state.pool).await.map_err(error_response)?;
    let outcome = apply_request(&state.pool, &state.mix_cache, user_id, &request)
        .await
        .map_err(error_response)?;
    Ok(Json(outcome))
}

fn notice_for_outcome(feedback: &FeedbackView, outcome: &FeedbackOutcome) -> FeedbackNotice {
    let message = if !outcome.changed {
        "No change needed; feedback is already up to date.".to_string()
    } else {
        match outcome
            .feedback
            .as_ref()
            .map(|record| record.signal.as_str())
        {
            Some("like") => "Liked. Feedback saved.".to_string(),
            Some("dislike") => {
                "Disliked. This Track is excluded from future candidates.".to_string()
            }
            Some("not_interested") => {
                "Not interested. This Track is excluded from future candidates.".to_string()
            }
            Some("exclude_artist") => "Artist excluded from future candidates.".to_string(),
            Some(_) => "Feedback saved.".to_string(),
            None => "Feedback cleared.".to_string(),
        }
    };

    // Undo restores the server-observed previous row. When the action created a
    // row, undo retracts that normalized row's actual target instead of guessing
    // from the submitted fields. This distinction is essential for a
    // track_id-only exclude_artist request: its actual target is an Artist, not
    // the Track used to resolve that Artist.
    let undo = if !outcome.changed {
        None
    } else if let Some(previous) = outcome.previous_feedback.as_ref() {
        Some(FeedbackRequest {
            track_id: previous.track_id,
            artist_id: previous.artist_id,
            source_track_id: previous.source_track_id,
            anchor_track_id: previous.anchor_track_id,
            context: Some(previous.context.clone()),
            signal: previous.signal.clone(),
            return_to: Some(feedback.return_to.clone()),
            fragment: Some("track".to_string()),
            view_track_id: Some(feedback.track_id),
            view_context: Some(feedback.context.clone()),
        })
    } else {
        outcome.feedback.as_ref().map(|actual| FeedbackRequest {
            track_id: actual.track_id,
            artist_id: actual.artist_id,
            source_track_id: actual.source_track_id,
            anchor_track_id: actual.anchor_track_id,
            context: Some(actual.context.clone()),
            signal: "retract".to_string(),
            return_to: Some(feedback.return_to.clone()),
            fragment: Some("track".to_string()),
            view_track_id: Some(feedback.track_id),
            view_context: Some(feedback.context.clone()),
        })
    };
    FeedbackNotice { message, undo }
}

fn feedback_fragment_response(feedback: FeedbackView) -> Result<Response, Response> {
    let identity = feedback.identity.clone();
    let container = format!("track-feedback-{}", feedback.track_id);
    let track_id = feedback.track_id.to_string();
    let html = FeedbackFragmentTemplate { feedback }
        .render()
        .map(Html)
        .map_err(|error| error_response(internal(error, "failed to render feedback fragment")))?;
    let mut response = html.into_response();
    for (name, value) in [
        ("HX-Feedback-Identity", identity),
        ("HX-Feedback-Container", container),
        ("HX-Feedback-Track-ID", track_id),
    ] {
        let value = HeaderValue::from_str(&value).map_err(|error| {
            error_response(internal(error, "invalid feedback response identity"))
        })?;
        response.headers_mut().insert(name, value);
    }
    Ok(response)
}

/// Server-rendered form handler for POST /feedback. Ordinary posts retain the
/// local redirect. Opted-in HTMX posts receive only the fresh Track-feedback
/// fragment, leaving the document, player, Session, and Queue untouched.
pub async fn submit_form(
    State(state): State<Arc<crate::routes::AppState>>,
    headers: HeaderMap,
    Form(request): Form<FeedbackRequest>,
) -> Result<Response, Response> {
    let return_to = safe_return_to(request.return_to.as_deref()).map_err(error_response)?;
    if request
        .fragment
        .as_deref()
        .is_some_and(|fragment| fragment != "track")
    {
        return Err(error_response(invalid("unknown feedback fragment")));
    }
    let fragment_view = if request.fragment.as_deref() == Some("track") {
        let track_id = request.view_track_id.ok_or_else(|| {
            error_response(invalid("Track feedback fragments require view_track_id"))
        })?;
        validate_id(track_id, "view_track_id").map_err(error_response)?;
        let context = request.view_context.as_deref().ok_or_else(|| {
            error_response(invalid("Track feedback fragments require view_context"))
        })?;
        let context = normalize_context(Some(context)).map_err(error_response)?;
        Some((track_id, context))
    } else {
        None
    };
    let wants_fragment = request.fragment.as_deref() == Some("track")
        && headers
            .get("HX-Request")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    let user_id = host_id(&state.pool).await.map_err(error_response)?;
    if let Some((track_id, context)) = fragment_view.as_ref() {
        // Validate the viewed Track before committing an action for a different
        // target. The post-write load below then supplies the fresh controls.
        load_track_view(&state.pool, user_id, *track_id, context, &return_to)
            .await
            .map_err(error_response)?;
    }
    let outcome = apply_request(&state.pool, &state.mix_cache, user_id, &request)
        .await
        .map_err(error_response)?;
    if wants_fragment {
        let (track_id, context) = fragment_view.expect("fragment view was validated above");
        let mut feedback = load_track_view(&state.pool, user_id, track_id, &context, &return_to)
            .await
            .map_err(error_response)?;
        feedback.notice = Some(notice_for_outcome(&feedback, &outcome));
        return feedback_fragment_response(feedback);
    }
    Ok(Redirect::to(&return_to).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_redirects_are_local_header_safe_paths() {
        assert_eq!(
            safe_return_to(Some("/mixes?genre=off")).unwrap(),
            "/mixes?genre=off"
        );
        for value in [
            "https://example.test",
            "//example.test",
            "/mixes\\@example.test",
            "/mixes with spaces",
            "/mixes/\u{00e9}",
            "/mixes\n",
        ] {
            assert!(safe_return_to(Some(value)).is_err(), "accepted {value:?}");
        }
    }

    #[test]
    fn affinity_caps_are_deterministic_and_missing_metadata_is_neutral() {
        let mut profile = FeedbackProfile::default();
        profile.liked_track_ids.insert(1);
        profile.liked_artist_counts.insert(7, 99);
        profile.liked_genre_counts.insert("rock".to_string(), 99);
        assert_eq!(profile.affinity_boost(1, &[7], &["rock".into()]), 0.5);
        assert_eq!(
            profile.affinity_boost(2, &[7], &["rock".into()]),
            ARTIST_LIKE_BOOST_CAP + GENRE_LIKE_BOOST_CAP
        );
        assert_eq!(profile.affinity_boost(2, &[], &[]), 0.0);

        let mut reordered = FeedbackProfile::default();
        reordered.liked_genre_counts.insert("rock".to_string(), 99);
        reordered.liked_artist_counts.insert(7, 99);
        reordered.liked_track_ids.insert(1);
        assert_eq!(profile.fingerprint(), reordered.fingerprint());
    }
}
