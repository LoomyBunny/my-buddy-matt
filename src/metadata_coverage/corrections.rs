//! Safe, explicit Metadata Corrections and the corrected-metadata read policy.
//!
//! Corrections are per-User, append-only overlays in app-owned SQLite. They
//! never write Media Files or change Track/Artist/Album identity, listening
//! history, saved Mixes, or sonic Enrichment. The HTTP handlers in this module
//! are deliberately self-contained so the main router can wire them without
//! changing this module's ownership boundaries.

use std::collections::{BTreeSet, HashMap};
use std::fmt::{Display, Formatter};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use askama::Template;
use axum::{
    Extension, Form, Router,
    extract::{Path, Query},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, Sqlite, SqliteConnection, SqlitePool, Transaction};
use unicode_normalization::UnicodeNormalization;

use crate::library::normalize_component;
use crate::metadata_tags::{IdentifierKind, validate_identifier};
use crate::mixes::{MixTrack, PlayableTrack};
use crate::up_next;

pub const CORRECTED_METADATA_POLICY_VERSION: &str = "corrected-metadata-v1";
const POLICY_BATCH_SIZE: usize = 200;
const HISTORY_LIMIT: i64 = 100;
const MAX_VALUE_CHARS: usize = 4096;
const MAX_SOURCE_CHARS: usize = 128;
const MAX_KEY_CHARS: usize = 128;

/// SQL shared by coverage and recommendation-profile queries. It has exactly
/// one bind: the User whose corrections and listening history are being read.
/// `effective_track_genres` intentionally excludes blank/unknown values; an
/// empty effective set is neutral, not an eligibility predicate. Original
/// stored values remain verbatim, while new corrections are normalized. Clear
/// matches the normalized key or exact raw stored value; legacy fallback uses
/// SQLite-compatible lower/trim in both SQL and Rust.
pub(crate) const CORRECTION_CTE: &str = r#"
request_user(id) AS (
    SELECT ?
),
current_corrections AS (
    SELECT c.*
    FROM metadata_corrections c
    JOIN request_user ru ON ru.id = c.user_id
    WHERE NOT EXISTS (
        SELECT 1 FROM metadata_corrections newer
        WHERE newer.user_id = c.user_id
          AND newer.track_id = c.track_id
          AND newer.field = c.field
          AND newer.value_key = c.value_key
          AND newer.id > c.id
    )
),
original_track_genres AS (
    SELECT tg.track_id, tg.normalized_value
    FROM track_genres tg
    WHERE lower(trim(tg.normalized_value)) NOT IN ('', 'unknown')
    UNION
    SELECT t.id, lower(trim(t.genre))
    FROM tracks t
    WHERE t.genre IS NOT NULL
      AND lower(trim(t.genre)) NOT IN ('', 'unknown')
      AND NOT EXISTS (
        SELECT 1 FROM track_genres tg
        WHERE tg.track_id = t.id
          AND lower(trim(tg.normalized_value)) NOT IN ('', 'unknown')
      )
),
effective_track_genres AS (
    SELECT o.track_id, o.normalized_value
    FROM original_track_genres o
    WHERE NOT EXISTS (
        SELECT 1 FROM current_corrections c
        WHERE c.track_id = o.track_id AND c.field = 'genre'
          AND (
            (c.operation = 'clear'
              AND (c.value_key = o.normalized_value OR c.raw_value = o.normalized_value))
            OR
            (c.operation = 'set' AND lower(trim(c.normalized_value)) = 'unknown'
              AND (c.value_key = o.normalized_value OR c.raw_value = o.normalized_value))
          )
    )
    UNION
    SELECT c.track_id, c.normalized_value
    FROM current_corrections c
    WHERE c.field = 'genre' AND c.operation = 'set'
      AND lower(trim(c.normalized_value)) NOT IN ('', 'unknown')
)
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorrectionField {
    Title,
    ArtistNames,
    AlbumTitle,
    Genre,
    Identifier,
    EnrichmentNote,
}

impl CorrectionField {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::ArtistNames => "artist_names",
            Self::AlbumTitle => "album_title",
            Self::Genre => "genre",
            Self::Identifier => "identifier",
            Self::EnrichmentNote => "enrichment_note",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "title" => Some(Self::Title),
            "artist_names" => Some(Self::ArtistNames),
            "album_title" => Some(Self::AlbumTitle),
            "genre" => Some(Self::Genre),
            "identifier" => Some(Self::Identifier),
            "enrichment_note" => Some(Self::EnrichmentNote),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorrectionOperation {
    Set,
    Clear,
}

impl CorrectionOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Clear => "clear",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "set" => Some(Self::Set),
            "clear" => Some(Self::Clear),
            _ => None,
        }
    }
}

/// A validated write request. `normalized_value` is deliberately computed by
/// the server from `raw_value`; clients cannot assert a different normalization.
#[derive(Debug, Clone)]
pub struct CorrectionInput {
    pub track_id: i64,
    pub user_id: i64,
    pub field: CorrectionField,
    pub value_key: Option<String>,
    pub operation: CorrectionOperation,
    pub source: String,
    pub raw_value: String,
    pub idempotency_key: String,
    /// Required when replacing a different current correction for the same
    /// User/Track/field/key. Original scanner conflicts never require this
    /// flag; the original evidence remains visible either way.
    pub supersede: bool,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct CorrectionRecord {
    pub id: i64,
    pub track_id: i64,
    pub user_id: i64,
    pub field: String,
    pub value_key: String,
    pub operation: String,
    pub source: String,
    pub raw_value: String,
    pub normalized_value: String,
    pub display_value: String,
    pub idempotency_key: String,
    pub supersedes_id: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct CorrectionOutcome {
    pub created: bool,
    pub correction: CorrectionRecord,
}

#[derive(Debug)]
pub enum CorrectionError {
    Invalid(String),
    Conflict(String),
    NotFound(String),
    Internal(anyhow::Error),
}

impl Display for CorrectionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::Conflict(message) | Self::NotFound(message) => {
                formatter.write_str(message)
            }
            Self::Internal(error) => write!(formatter, "{error:#}"),
        }
    }
}

impl std::error::Error for CorrectionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Internal(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl CorrectionError {
    fn status(&self) -> StatusCode {
        match self {
            Self::Invalid(_) => StatusCode::BAD_REQUEST,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

fn invalid(message: impl Into<String>) -> CorrectionError {
    CorrectionError::Invalid(message.into())
}

fn conflict(message: impl Into<String>) -> CorrectionError {
    CorrectionError::Conflict(message.into())
}

fn internal(error: anyhow::Error, message: &'static str) -> CorrectionError {
    CorrectionError::Internal(error.context(message))
}

#[derive(Debug)]
struct ValidatedCorrection {
    field: CorrectionField,
    value_key: String,
    operation: CorrectionOperation,
    source: String,
    raw_value: String,
    normalized_value: String,
    display_value: String,
}

fn char_len(value: &str) -> usize {
    value.chars().count()
}

fn display_value(value: &str) -> String {
    value.trim().nfc().collect()
}

fn valid_idempotency_key(value: &str) -> bool {
    !value.is_empty()
        && char_len(value) <= MAX_KEY_CHARS
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':' | b'.'))
}

fn normalize_identifier(kind: IdentifierKind, raw: &str) -> Result<String, CorrectionError> {
    if kind == IdentifierKind::Unparsed {
        return Err(invalid(
            "unparsed identifier diagnostics cannot be corrected as identifiers",
        ));
    }
    let trimmed = raw.trim();
    validate_identifier(kind, trimmed).map_err(invalid)?;
    let normalized = if kind.is_mbid() || kind == IdentifierKind::AcoustId {
        trimmed.to_lowercase()
    } else if kind == IdentifierKind::Isrc {
        trimmed.replace('-', "").to_uppercase()
    } else {
        display_value(trimmed)
    };
    if normalized.is_empty() {
        return Err(invalid("identifier must not be empty after normalization"));
    }
    Ok(normalized)
}

fn validate_input(input: &CorrectionInput) -> Result<ValidatedCorrection, CorrectionError> {
    if input.track_id <= 0 || input.user_id <= 0 {
        return Err(invalid("Track and User IDs must be positive integers"));
    }
    let source = input.source.trim();
    if source.is_empty() || char_len(source) > MAX_SOURCE_CHARS {
        return Err(invalid("source must contain between 1 and 128 characters"));
    }
    if char_len(&input.raw_value) > MAX_VALUE_CHARS {
        return Err(invalid("raw_value must contain at most 4096 characters"));
    }
    if !valid_idempotency_key(&input.idempotency_key) {
        return Err(invalid(
            "idempotency_key must be 1–128 ASCII letters, digits, '-', '_', ':', or '.'",
        ));
    }

    let supplied_key = input.value_key.as_deref().unwrap_or("").trim();
    let (value_key, normalized_value) = match input.field {
        CorrectionField::Title
        | CorrectionField::ArtistNames
        | CorrectionField::AlbumTitle
        | CorrectionField::EnrichmentNote => {
            if !supplied_key.is_empty() {
                return Err(invalid("this correction field does not accept value_key"));
            }
            let normalized = normalize_component(&input.raw_value);
            if input.operation == CorrectionOperation::Set && normalized.is_empty() {
                return Err(invalid("a set correction requires a nonblank raw_value"));
            }
            (String::new(), normalized)
        }
        CorrectionField::Genre => {
            let normalized = normalize_component(&input.raw_value);
            if normalized.is_empty() {
                return Err(invalid("genre corrections require a nonblank raw_value"));
            }
            if !supplied_key.is_empty() && supplied_key != normalized {
                return Err(invalid("genre value_key must equal its normalized value"));
            }
            (normalized.clone(), normalized)
        }
        CorrectionField::Identifier => {
            let kind = IdentifierKind::from_str(supplied_key)
                .ok_or_else(|| invalid("unknown identifier kind"))?;
            if kind == IdentifierKind::Unparsed {
                return Err(invalid(
                    "unparsed diagnostics are not correctable identifiers",
                ));
            }
            let normalized = if input.operation == CorrectionOperation::Set {
                normalize_identifier(kind, &input.raw_value)?
            } else if input.raw_value.trim().is_empty() {
                String::new()
            } else {
                // Clearing malformed evidence is allowed; the raw malformed
                // value remains provenance and is never made valid by clearing.
                normalize_component(&input.raw_value)
            };
            (kind.as_str().to_string(), normalized)
        }
    };
    if char_len(&normalized_value) > MAX_VALUE_CHARS || char_len(&value_key) > MAX_VALUE_CHARS {
        return Err(invalid("normalized correction value is too long"));
    }
    let display = if input.operation == CorrectionOperation::Clear {
        String::new()
    } else {
        match input.field {
            CorrectionField::Title
            | CorrectionField::ArtistNames
            | CorrectionField::AlbumTitle
            | CorrectionField::EnrichmentNote => display_value(&input.raw_value),
            CorrectionField::Genre | CorrectionField::Identifier => normalized_value.clone(),
        }
    };
    if char_len(&display) > MAX_VALUE_CHARS {
        return Err(invalid("display correction value is too long"));
    }

    Ok(ValidatedCorrection {
        field: input.field,
        value_key,
        operation: input.operation,
        source: source.to_string(),
        raw_value: input.raw_value.clone(),
        normalized_value,
        display_value: display,
    })
}

const RECORD_COLUMNS: &str = "id, track_id, user_id, field, value_key, operation, source, \
     raw_value, normalized_value, display_value, idempotency_key, supersedes_id, created_at";

async fn record_by_idempotency_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    key: &str,
) -> Result<Option<CorrectionRecord>> {
    let sql = format!(
        "SELECT {RECORD_COLUMNS} FROM metadata_corrections \
         WHERE user_id = ? AND idempotency_key = ?"
    );
    sqlx::query_as::<_, CorrectionRecord>(&sql)
        .bind(user_id)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await
        .context("failed to load idempotent Metadata Correction")
}

async fn current_record_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    track_id: i64,
    field: &str,
    value_key: &str,
) -> Result<Option<CorrectionRecord>> {
    let sql = format!(
        "SELECT {RECORD_COLUMNS} FROM metadata_corrections \
         WHERE user_id = ? AND track_id = ? AND field = ? AND value_key = ? \
         ORDER BY id DESC LIMIT 1"
    );
    sqlx::query_as::<_, CorrectionRecord>(&sql)
        .bind(user_id)
        .bind(track_id)
        .bind(field)
        .bind(value_key)
        .fetch_optional(&mut **tx)
        .await
        .context("failed to load current Metadata Correction")
}

fn same_idempotent_payload(
    record: &CorrectionRecord,
    input: &CorrectionInput,
    value: &ValidatedCorrection,
) -> bool {
    record.track_id == input.track_id
        && record.field == value.field.as_str()
        && record.value_key == value.value_key
        && record.operation == value.operation.as_str()
        && record.source == value.source
        && record.raw_value == value.raw_value
        && record.normalized_value == value.normalized_value
        && record.display_value == value.display_value
}

/// Store one explicit correction. Retries with the same User and idempotency
/// key return the original row; reusing that key for another payload is a
/// conflict. A different raw value, normalized value, display value, or
/// operation for an existing current correction requires `supersede = true`,
/// and the superseded row remains in history.
pub async fn store_correction(
    pool: &SqlitePool,
    input: &CorrectionInput,
) -> Result<CorrectionOutcome, CorrectionError> {
    let value = validate_input(input)?;
    let mut tx = crate::db::begin_immediate(pool)
        .await
        .map_err(|error| internal(error, "failed to begin Metadata Correction transaction"))?;

    let track_exists =
        sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM tracks WHERE id = ?)")
            .bind(input.track_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| internal(error.into(), "failed to check correction Track"))?;
    let user_exists =
        sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM users WHERE id = ?)")
            .bind(input.user_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| internal(error.into(), "failed to check correction User"))?;
    if track_exists != 1 {
        return Err(CorrectionError::NotFound(format!(
            "Track {} does not exist",
            input.track_id
        )));
    }
    if user_exists != 1 {
        return Err(CorrectionError::NotFound(format!(
            "User {} does not exist",
            input.user_id
        )));
    }

    if let Some(existing) = record_by_idempotency_tx(&mut tx, input.user_id, &input.idempotency_key)
        .await
        .map_err(|error| internal(error, "failed to check correction idempotency"))?
    {
        if same_idempotent_payload(&existing, input, &value) {
            tx.commit().await.map_err(|error| {
                internal(error.into(), "failed to finish idempotent correction")
            })?;
            return Ok(CorrectionOutcome {
                created: false,
                correction: existing,
            });
        }
        return Err(conflict(
            "idempotency_key was already used for a different correction payload",
        ));
    }

    let current = current_record_tx(
        &mut tx,
        input.user_id,
        input.track_id,
        value.field.as_str(),
        &value.value_key,
    )
    .await
    .map_err(|error| internal(error, "failed to check correction conflicts"))?;
    if let Some(previous) = current.as_ref()
        && (previous.operation != value.operation.as_str()
            || previous.raw_value != value.raw_value
            || previous.normalized_value != value.normalized_value
            || previous.display_value != value.display_value)
        && !input.supersede
    {
        return Err(conflict(
            "a different current correction exists; review it and explicitly confirm supersession",
        ));
    }
    let supersedes_id = current.as_ref().map(|previous| previous.id);

    let insert_sql = format!(
        "INSERT INTO metadata_corrections (\
            track_id, user_id, field, value_key, operation, source, raw_value, \
            normalized_value, display_value, idempotency_key, supersedes_id\
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         RETURNING {RECORD_COLUMNS}"
    );
    let correction = sqlx::query_as::<_, CorrectionRecord>(&insert_sql)
        .bind(input.track_id)
        .bind(input.user_id)
        .bind(value.field.as_str())
        .bind(&value.value_key)
        .bind(value.operation.as_str())
        .bind(&value.source)
        .bind(&value.raw_value)
        .bind(&value.normalized_value)
        .bind(&value.display_value)
        .bind(&input.idempotency_key)
        .bind(supersedes_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| internal(error.into(), "failed to store Metadata Correction"))?;

    // Every new overlay conservatively invalidates prepared ranking inputs.
    // The integrator must include the corrected policy in the next preparation;
    // old prepared lists must never silently retain pre-correction ordering.
    up_next::invalidate_ranking_inputs_tx(&mut tx)
        .await
        .map_err(|error| internal(error, "failed to invalidate prepared ranking inputs"))?;
    tx.commit()
        .await
        .map_err(|error| internal(error.into(), "failed to commit Metadata Correction"))?;
    Ok(CorrectionOutcome {
        created: true,
        correction,
    })
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct EffectiveIdentifier {
    pub kind: String,
    pub value: String,
    pub valid: bool,
    pub source: String,
    pub correction_id: Option<i64>,
    pub media_file_id: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct EffectiveMetadata {
    pub track_id: i64,
    pub title: String,
    pub artist_names: String,
    pub album_title: String,
    pub genres: Vec<String>,
    pub identifiers: Vec<EffectiveIdentifier>,
    pub enrichment_note: String,
    pub corrected_fields: Vec<String>,
}

#[derive(Debug, FromRow)]
struct PolicyTrackRow {
    id: i64,
    title: String,
    album_title: String,
    album_artist_name: String,
    legacy_genre: Option<String>,
}

#[derive(Debug, FromRow)]
struct PolicyIdentifierRow {
    track_id: i64,
    media_file_id: i64,
    identifier_kind: String,
    value: String,
    is_valid: bool,
}

fn placeholders(len: usize) -> String {
    vec!["?"; len].join(",")
}

async fn current_corrections_for_tracks_conn(
    connection: &mut SqliteConnection,
    user_id: i64,
    track_ids: &[i64],
) -> Result<HashMap<i64, Vec<CorrectionRecord>>> {
    let mut result: HashMap<i64, Vec<CorrectionRecord>> = HashMap::new();
    for chunk in track_ids.chunks(POLICY_BATCH_SIZE) {
        if chunk.is_empty() {
            continue;
        }
        let sql = format!(
            "SELECT {RECORD_COLUMNS} FROM metadata_corrections c \
             WHERE c.user_id = ? AND c.track_id IN ({}) \
             AND NOT EXISTS (\
               SELECT 1 FROM metadata_corrections newer \
               WHERE newer.user_id = c.user_id AND newer.track_id = c.track_id \
                 AND newer.field = c.field AND newer.value_key = c.value_key \
                 AND newer.id > c.id\
             ) ORDER BY c.track_id, c.field, c.value_key, c.id",
            placeholders(chunk.len())
        );
        let mut query = sqlx::query_as::<_, CorrectionRecord>(&sql).bind(user_id);
        for track_id in chunk {
            query = query.bind(track_id);
        }
        for row in query
            .fetch_all(&mut *connection)
            .await
            .context("failed to load current Metadata Corrections")?
        {
            result.entry(row.track_id).or_default().push(row);
        }
    }
    Ok(result)
}

/// SQLite's built-in lower/trim is ASCII-oriented. Keep this small helper
/// beside the SQL policy so legacy fallback values have exactly the same
/// representation in Rust and SQLite instead of pretending SQLite case-folds
/// Unicode like the scanner does.
fn sql_lower_trim(value: &str) -> String {
    value
        .trim_matches(' ')
        .chars()
        .map(|character| character.to_ascii_lowercase())
        .collect()
}

fn stored_genre(value: &str) -> Option<String> {
    let normalized = sql_lower_trim(value);
    (!normalized.is_empty() && normalized != "unknown").then(|| value.to_string())
}

fn legacy_genre(value: &str) -> Option<String> {
    let normalized = sql_lower_trim(value);
    (!normalized.is_empty() && normalized != "unknown").then_some(normalized)
}

/// New corrected values use the scanner's conservative Unicode normalization.
fn usable_genre(value: &str) -> Option<String> {
    let normalized = normalize_component(value);
    (!normalized.is_empty() && normalized != "unknown").then_some(normalized)
}

fn apply_correction_overlays(
    track: &PolicyTrackRow,
    artist_names: String,
    original_genres: BTreeSet<String>,
    original_identifiers: Vec<PolicyIdentifierRow>,
    corrections: &[CorrectionRecord],
) -> EffectiveMetadata {
    let mut title = track.title.clone();
    let mut artist_names = artist_names;
    let mut album_title = track.album_title.clone();
    let mut genres = original_genres;
    let mut corrected_fields = BTreeSet::new();
    let mut enrichment_note = String::new();
    let mut identifier_overlays: HashMap<String, &CorrectionRecord> = HashMap::new();

    for correction in corrections {
        corrected_fields.insert(correction.field.clone());
        match correction.field.as_str() {
            "title" => {
                title = if correction.operation == "set" {
                    correction.display_value.clone()
                } else {
                    String::new()
                };
            }
            "artist_names" => {
                artist_names = if correction.operation == "set" {
                    correction.display_value.clone()
                } else {
                    String::new()
                };
            }
            "album_title" => {
                album_title = if correction.operation == "set" {
                    correction.display_value.clone()
                } else {
                    String::new()
                };
            }
            "genre" => {
                if correction.operation == "clear" {
                    genres.remove(&correction.value_key);
                    genres.remove(&correction.raw_value);
                } else if let Some(genre) = usable_genre(&correction.normalized_value) {
                    genres.insert(genre);
                } else {
                    // Explicit unknown is a neutral clear for the matching
                    // original value, matching the SQL overlay predicate.
                    genres.remove(&correction.value_key);
                    genres.remove(&correction.raw_value);
                }
            }
            "identifier" => {
                identifier_overlays.insert(correction.value_key.clone(), correction);
            }
            "enrichment_note" => {
                enrichment_note = if correction.operation == "set" {
                    correction.display_value.clone()
                } else {
                    String::new()
                };
            }
            _ => {}
        }
    }

    let mut identifiers = Vec::new();
    for row in original_identifiers {
        if identifier_overlays.contains_key(&row.identifier_kind) {
            continue;
        }
        identifiers.push(EffectiveIdentifier {
            kind: row.identifier_kind,
            value: row.value,
            valid: row.is_valid,
            source: "embedded-tag".to_string(),
            correction_id: None,
            media_file_id: Some(row.media_file_id),
        });
    }
    for (kind, correction) in identifier_overlays {
        if correction.operation == "set" {
            identifiers.push(EffectiveIdentifier {
                kind,
                value: correction.normalized_value.clone(),
                valid: true,
                source: correction.source.clone(),
                correction_id: Some(correction.id),
                media_file_id: None,
            });
        }
    }
    identifiers.sort_by(|left, right| {
        (&left.kind, &left.value, left.media_file_id).cmp(&(
            &right.kind,
            &right.value,
            right.media_file_id,
        ))
    });

    EffectiveMetadata {
        track_id: track.id,
        title,
        artist_names,
        album_title,
        genres: genres.into_iter().collect(),
        identifiers,
        enrichment_note,
        corrected_fields: corrected_fields.into_iter().collect(),
    }
}

async fn load_effective_metadata_for_tracks_conn(
    connection: &mut SqliteConnection,
    user_id: i64,
    track_ids: &[i64],
) -> Result<HashMap<i64, EffectiveMetadata>> {
    let mut tracks = HashMap::new();
    let mut artist_names: HashMap<i64, String> = HashMap::new();
    let mut original_genres: HashMap<i64, BTreeSet<String>> = HashMap::new();
    let mut genre_row_counts: HashMap<i64, i64> = HashMap::new();
    let mut original_identifiers: HashMap<i64, Vec<PolicyIdentifierRow>> = HashMap::new();

    for chunk in track_ids.chunks(POLICY_BATCH_SIZE) {
        if chunk.is_empty() {
            continue;
        }
        let ids = placeholders(chunk.len());
        let track_sql = format!(
            "SELECT t.id, t.title, a.title AS album_title, \
                    album_artist.name AS album_artist_name, t.genre AS legacy_genre \
             FROM tracks t JOIN albums a ON a.id = t.album_id \
             JOIN artists album_artist ON album_artist.id = a.album_artist_id \
             WHERE t.id IN ({ids})"
        );
        let mut track_query = sqlx::query_as::<_, PolicyTrackRow>(&track_sql);
        for track_id in chunk {
            track_query = track_query.bind(track_id);
        }
        for row in track_query
            .fetch_all(&mut *connection)
            .await
            .context("failed to load Tracks for corrected Metadata policy")?
        {
            tracks.insert(row.id, row);
        }

        let artist_sql = format!(
            "SELECT ta.track_id, ar.name FROM track_artists ta \
             JOIN artists ar ON ar.id = ta.artist_id \
             WHERE ta.track_id IN ({ids}) ORDER BY ta.track_id, ta.position, ar.id"
        );
        let mut artist_query = sqlx::query_as::<_, (i64, String)>(&artist_sql);
        for track_id in chunk {
            artist_query = artist_query.bind(track_id);
        }
        let mut artist_parts: HashMap<i64, Vec<String>> = HashMap::new();
        for (track_id, name) in artist_query
            .fetch_all(&mut *connection)
            .await
            .context("failed to load Artists for corrected Metadata policy")?
        {
            artist_parts.entry(track_id).or_default().push(name);
        }
        for (track_id, names) in artist_parts {
            artist_names.insert(track_id, names.join(", "));
        }

        let genre_sql = format!(
            "SELECT track_id, normalized_value FROM track_genres WHERE track_id IN ({ids})"
        );
        let mut genre_query = sqlx::query_as::<_, (i64, String)>(&genre_sql);
        for track_id in chunk {
            genre_query = genre_query.bind(track_id);
        }
        for (track_id, genre) in genre_query
            .fetch_all(&mut *connection)
            .await
            .context("failed to load genres for corrected Metadata policy")?
        {
            if let Some(genre) = stored_genre(&genre) {
                *genre_row_counts.entry(track_id).or_default() += 1;
                original_genres.entry(track_id).or_default().insert(genre);
            }
        }

        let identifier_sql = format!(
            "SELECT mf.track_id, o.media_file_id, o.identifier_kind, o.value, o.is_valid \
             FROM media_file_identifier_observations o \
             JOIN media_files mf ON mf.id = o.media_file_id \
             WHERE mf.track_id IN ({ids}) AND mf.identifier_version = 1 \
             ORDER BY mf.track_id, o.identifier_kind, o.media_file_id, o.value_order"
        );
        let mut identifier_query = sqlx::query_as::<_, PolicyIdentifierRow>(&identifier_sql);
        for track_id in chunk {
            identifier_query = identifier_query.bind(track_id);
        }
        for row in identifier_query
            .fetch_all(&mut *connection)
            .await
            .context("failed to load identifiers for corrected Metadata policy")?
        {
            original_identifiers
                .entry(row.track_id)
                .or_default()
                .push(row);
        }
    }

    // Match the existing recommendation fallback: legacy display genre is used
    // when the normalized Track genre relation has no usable rows. In particular,
    // an unknown-only relation must not hide a legacy display genre.
    for (track_id, track) in &tracks {
        if genre_row_counts.get(track_id).copied().unwrap_or(0) == 0
            && let Some(genre) = track.legacy_genre.as_deref()
            && let Some(genre) = legacy_genre(genre)
        {
            original_genres.entry(*track_id).or_default().insert(genre);
        }
        if !artist_names.contains_key(track_id) {
            artist_names.insert(*track_id, track.album_artist_name.clone());
        }
    }

    let corrections = current_corrections_for_tracks_conn(connection, user_id, track_ids).await?;
    let mut result = HashMap::new();
    for (track_id, track) in tracks {
        let empty_corrections = Vec::new();
        let effective = apply_correction_overlays(
            &track,
            artist_names.remove(&track_id).unwrap_or_default(),
            original_genres.remove(&track_id).unwrap_or_default(),
            original_identifiers.remove(&track_id).unwrap_or_default(),
            corrections.get(&track_id).unwrap_or(&empty_corrections),
        );
        result.insert(track_id, effective);
    }
    Ok(result)
}

async fn load_effective_metadata_for_tracks(
    pool: &SqlitePool,
    user_id: i64,
    track_ids: &[i64],
) -> Result<HashMap<i64, EffectiveMetadata>> {
    // Keep every relation and correction read on one SQLite snapshot. This
    // prevents a concurrent correction from producing a mixed-version DTO.
    let mut tx = pool
        .begin()
        .await
        .context("failed to begin corrected Metadata read snapshot")?;
    let result = load_effective_metadata_for_tracks_conn(&mut tx, user_id, track_ids).await?;
    tx.commit()
        .await
        .context("failed to finish corrected Metadata read snapshot")?;
    Ok(result)
}

/// Transaction-taking form for prepared reads that already own a snapshot.
pub async fn load_effective_metadata_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    track_id: i64,
) -> Result<Option<EffectiveMetadata>> {
    Ok(
        load_effective_metadata_for_tracks_conn(tx, user_id, &[track_id])
            .await?
            .remove(&track_id),
    )
}

/// Load the effective per-User overlay for one Track. `None` means the Track
/// does not exist; unavailable Tracks are still readable for review.
pub async fn load_effective_metadata(
    pool: &SqlitePool,
    user_id: i64,
    track_id: i64,
) -> Result<Option<EffectiveMetadata>> {
    Ok(
        load_effective_metadata_for_tracks(pool, user_id, &[track_id])
            .await?
            .remove(&track_id),
    )
}

/// Return effective genre values for recommendation integrations. New
/// corrections are normalized; original stored values remain verbatim. The
/// returned map contains every existing requested Track, including an empty
/// vector for missing/cleared genres; callers must not turn that into an
/// exclusion. Unknown-only relations retain the legacy fallback when usable.
pub async fn effective_genres(
    pool: &SqlitePool,
    user_id: i64,
    track_ids: &[i64],
) -> Result<HashMap<i64, Vec<String>>> {
    Ok(load_effective_metadata_for_tracks(pool, user_id, track_ids)
        .await?
        .into_iter()
        .map(|(track_id, metadata)| (track_id, metadata.genres))
        .collect())
}

/// Connection-bound form of `effective_genres` for owner-fenced ranking reads.
pub(crate) async fn effective_genres_conn(
    connection: &mut SqliteConnection,
    user_id: i64,
    track_ids: &[i64],
) -> Result<HashMap<i64, Vec<String>>> {
    Ok(
        load_effective_metadata_for_tracks_conn(connection, user_id, track_ids)
            .await?
            .into_iter()
            .map(|(track_id, metadata)| (track_id, metadata.genres))
            .collect(),
    )
}

/// Apply display overlays and the complete effective genre policy to existing
/// recommendation DTOs, including uncorrected legacy fallback values so DTOs
/// and profile queries cannot disagree. Artist IDs, Album IDs, Track IDs, sonic
/// scores, history, and eligibility are intentionally not changed. Identifier
/// and Enrichment-note overlays are advisory/review data and do not affect ranking.
pub async fn apply_to_recommendation_tracks(
    pool: &SqlitePool,
    user_id: i64,
    tracks: &mut [MixTrack],
) -> Result<()> {
    let ids = tracks.iter().map(|track| track.id).collect::<Vec<_>>();
    let effective = load_effective_metadata_for_tracks(pool, user_id, &ids).await?;
    for track in tracks {
        let Some(metadata) = effective.get(&track.id) else {
            continue;
        };
        if metadata
            .corrected_fields
            .iter()
            .any(|field| field == "title")
        {
            track.title = if metadata.title.is_empty() {
                "Unknown".to_string()
            } else {
                metadata.title.clone()
            };
        }
        if metadata
            .corrected_fields
            .iter()
            .any(|field| field == "artist_names")
        {
            track.artist_names = if metadata.artist_names.is_empty() {
                "Unknown".to_string()
            } else {
                metadata.artist_names.clone()
            };
        }
        if metadata
            .corrected_fields
            .iter()
            .any(|field| field == "album_title")
        {
            track.album_title = if metadata.album_title.is_empty() {
                "Unknown".to_string()
            } else {
                metadata.album_title.clone()
            };
        }
        // Assign the complete policy set even without a genre correction so
        // legacy fallback values cannot diverge between DTOs and profiles.
        track.genres = metadata.genres.clone();
        track.genres_display = if track.genres.is_empty() {
            "Unknown".to_string()
        } else {
            track.genres.join(", ")
        };
    }
    Ok(())
}

fn apply_playable_metadata(
    tracks: &mut [PlayableTrack],
    effective: &HashMap<i64, EffectiveMetadata>,
) {
    for track in tracks {
        let Some(metadata) = effective.get(&track.id) else {
            continue;
        };
        if metadata
            .corrected_fields
            .iter()
            .any(|field| field == "title")
        {
            track.title = if metadata.title.is_empty() {
                "Unknown".to_string()
            } else {
                metadata.title.clone()
            };
        }
        if metadata
            .corrected_fields
            .iter()
            .any(|field| field == "artist_names")
        {
            track.artist_names = if metadata.artist_names.is_empty() {
                "Unknown".to_string()
            } else {
                metadata.artist_names.clone()
            };
        }
        if metadata
            .corrected_fields
            .iter()
            .any(|field| field == "album_title")
        {
            track.album_title = if metadata.album_title.is_empty() {
                "Unknown".to_string()
            } else {
                metadata.album_title.clone()
            };
            track.album_placeholder_svg =
                crate::placeholder::Placeholder::from_name(&track.album_title).svg();
        }
    }
}

/// Apply the display portion of the policy to prepared/playable recommendation
/// DTOs. Prepared Up Next stores candidate IDs and scores, so its read path must
/// apply current display overlays as well; this does not re-rank the list.
pub async fn apply_to_playable_tracks(
    pool: &SqlitePool,
    user_id: i64,
    tracks: &mut [PlayableTrack],
) -> Result<()> {
    let ids = tracks.iter().map(|track| track.id).collect::<Vec<_>>();
    let effective = load_effective_metadata_for_tracks(pool, user_id, &ids).await?;
    apply_playable_metadata(tracks, &effective);
    Ok(())
}

/// Same policy as `apply_to_playable_tracks`, but using the caller's existing
/// SQLite transaction so prepared Up Next retains one consistent read snapshot.
pub async fn apply_to_playable_tracks_tx(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    tracks: &mut [PlayableTrack],
) -> Result<()> {
    let ids = tracks.iter().map(|track| track.id).collect::<Vec<_>>();
    let effective = load_effective_metadata_for_tracks_conn(tx, user_id, &ids).await?;
    apply_playable_metadata(tracks, &effective);
    Ok(())
}

/// Top-eight effective genre counts for Full Listens, for the existing Mix and
/// prepared-Up-Next profile queries. The Optional cutoff uses the same
/// `crossed_at >= cutoff` semantics as the current ranker.
pub async fn effective_listen_genre_counts(
    pool: &SqlitePool,
    user_id: i64,
    cutoff: Option<&str>,
) -> Result<Vec<(String, i64)>> {
    let mut sql = format!(
        "WITH {CORRECTION_CTE} \
         SELECT normalized_value, COUNT(*) AS weight FROM (\
           SELECT DISTINCT fl.id, g.normalized_value \
           FROM track_full_listens fl \
           JOIN effective_track_genres g ON g.track_id = fl.track_id \
           WHERE fl.user_id = (SELECT id FROM request_user)"
    );
    if cutoff.is_some() {
        sql.push_str(" AND fl.crossed_at >= ?");
    }
    sql.push_str(" ) GROUP BY normalized_value ORDER BY weight DESC, normalized_value LIMIT 8");
    let mut query = sqlx::query_as::<_, (String, i64)>(&sql).bind(user_id);
    if let Some(cutoff) = cutoff {
        query = query.bind(cutoff);
    }
    query
        .fetch_all(pool)
        .await
        .context("failed to load corrected Full Listen genre profile")
}

/// Top-eight effective genre counts across available Tracks, used only when a
/// recommendation profile has no Full Listen history (the existing fallback).
pub async fn effective_library_genre_counts(
    pool: &SqlitePool,
    user_id: i64,
) -> Result<Vec<(String, i64)>> {
    let sql = format!(
        "WITH {CORRECTION_CTE} \
         SELECT g.normalized_value, COUNT(*) AS weight \
         FROM effective_track_genres g \
         JOIN tracks t ON t.id = g.track_id \
         JOIN media_files preferred \
           ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id \
         GROUP BY g.normalized_value \
         ORDER BY weight DESC, g.normalized_value LIMIT 8"
    );
    sqlx::query_as::<_, (String, i64)>(&sql)
        .bind(user_id)
        .fetch_all(pool)
        .await
        .context("failed to load corrected Library genre fallback")
}

/// Stable content fingerprint for cache/provenance integration. Row IDs and
/// timestamps are excluded; the policy version and effective current values
/// are included. Idempotent retries therefore do not change the fingerprint.
async fn correction_fingerprint_conn(
    connection: &mut SqliteConnection,
    user_id: i64,
) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"my-buddy-matt/corrected-metadata/v1\0");
    hasher.update(CORRECTED_METADATA_POLICY_VERSION.as_bytes());
    let mut after = 0i64;
    loop {
        let sql = format!(
            "SELECT {RECORD_COLUMNS} FROM metadata_corrections c \
             WHERE c.user_id = ? AND c.id > ? AND NOT EXISTS (\
               SELECT 1 FROM metadata_corrections newer \
               WHERE newer.user_id = c.user_id AND newer.track_id = c.track_id \
                 AND newer.field = c.field AND newer.value_key = c.value_key \
                 AND newer.id > c.id\
             ) ORDER BY c.id LIMIT 512"
        );
        let rows = sqlx::query_as::<_, CorrectionRecord>(&sql)
            .bind(user_id)
            .bind(after)
            .fetch_all(&mut *connection)
            .await
            .context("failed to fingerprint Metadata Corrections")?;
        if rows.is_empty() {
            break;
        }
        for row in &rows {
            let content = (
                row.track_id,
                &row.field,
                &row.value_key,
                &row.operation,
                &row.source,
                &row.raw_value,
                &row.normalized_value,
                &row.display_value,
            );
            let bytes = serde_json::to_vec(&content)
                .context("failed to serialize Metadata Correction fingerprint")?;
            hasher.update((bytes.len() as u64).to_be_bytes());
            hasher.update(bytes);
        }
        after = rows.last().expect("nonempty fingerprint batch").id;
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Stable content fingerprint for cache/provenance integration. Row IDs and
/// timestamps are excluded; the policy version and effective current values
/// are included. Idempotent retries therefore do not change the fingerprint.
pub async fn correction_fingerprint(pool: &SqlitePool, user_id: i64) -> Result<String> {
    // One deferred read transaction gives every keyset page the same SQLite
    // snapshot, so a concurrent supersession cannot be hashed as a hybrid state.
    let mut tx = pool
        .begin()
        .await
        .context("failed to begin Metadata Correction fingerprint snapshot")?;
    let fingerprint = correction_fingerprint_conn(&mut tx, user_id).await?;
    tx.commit()
        .await
        .context("failed to finish Metadata Correction fingerprint snapshot")?;
    Ok(fingerprint)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorrectionForm {
    field: Option<String>,
    value_key: Option<String>,
    operation: Option<String>,
    source: Option<String>,
    raw_value: Option<String>,
    idempotency_key: Option<String>,
    supersede: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorrectionPageQuery {
    saved: Option<String>,
}

#[derive(Debug, FromRow)]
struct HostRow {
    id: i64,
    display_name: String,
}

async fn load_host(pool: &SqlitePool) -> Result<HostRow> {
    sqlx::query_as::<_, HostRow>("SELECT id, display_name FROM users WHERE role = 'host'")
        .fetch_optional(pool)
        .await
        .context("failed to load Host for Metadata Corrections")?
        .ok_or_else(|| anyhow!("Host User does not exist"))
}

#[derive(Debug, FromRow)]
struct PageTrackRow {
    title: String,
    album_id: i64,
    album_title: String,
    normalized_identity_key: Option<String>,
    identity_diagnostic: Option<String>,
    preferred_path: Option<String>,
    legacy_genre: Option<String>,
}

#[derive(Debug, FromRow)]
struct PageIdentifierRow {
    identifier_kind: String,
    value: String,
    is_valid: bool,
    validation_error: Option<String>,
    media_file_id: i64,
    identifier_version: i64,
}

#[derive(Debug, FromRow)]
struct PageEnrichmentRow {
    analyzer_name: Option<String>,
    analyzer_version: Option<String>,
    source_media_file_id: Option<i64>,
    source_media_file_path: Option<String>,
    preferred_media_file_id: Option<i64>,
}

#[derive(Debug, FromRow)]
struct HistoryRow {
    id: i64,
    field: String,
    value_key: String,
    operation: String,
    source: String,
    raw_value: String,
    normalized_value: String,
    user_name: String,
    supersedes_id: Option<i64>,
    created_at: String,
}

#[derive(Debug)]
struct FormView {
    idempotency_key: String,
}

#[derive(Debug)]
struct FormsView {
    core: FormView,
    genre: FormView,
    identifier: FormView,
    enrichment: FormView,
}

#[derive(Debug)]
struct IdentifierView {
    kind: String,
    value: String,
    valid: bool,
    source: String,
    correction_id: Option<i64>,
    media_file_id: Option<i64>,
}

#[derive(Debug)]
struct OriginalIdentifierView {
    kind: String,
    value: String,
    valid: bool,
    validation_error: String,
    media_file_id: i64,
    identifier_version: i64,
}

#[derive(Debug)]
struct HistoryView {
    id: i64,
    field: String,
    value_key: String,
    operation: String,
    source: String,
    raw_value: String,
    normalized_value: String,
    user_name: String,
    supersedes_id: Option<i64>,
    created_at: String,
}

#[derive(Debug)]
struct CorrectionPageView {
    track_id: i64,
    album_id: i64,
    original_title: String,
    original_artist_names: String,
    original_album_title: String,
    original_genres: String,
    identity_key: String,
    core_diagnostic: String,
    preferred_path: String,
    effective: EffectiveMetadata,
    original_identifiers: Vec<OriginalIdentifierView>,
    identifiers: Vec<IdentifierView>,
    enrichment: String,
    history: Vec<HistoryView>,
    forms: FormsView,
    notice: String,
    error: String,
}

#[derive(Template)]
#[template(path = "metadata_correction.html")]
struct CorrectionTemplate<'a> {
    host_name: &'a str,
    htmx: bool,
    view: CorrectionPageView,
}

static NEXT_FORM_TOKEN: AtomicU64 = AtomicU64::new(1);

fn form_token(track_id: i64, kind: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sequence = NEXT_FORM_TOKEN.fetch_add(1, Ordering::Relaxed);
    let digest = Sha256::digest(format!("{track_id}:{kind}:{nanos}:{sequence}").as_bytes());
    format!("{kind}-{:x}", digest)
}

fn forms(track_id: i64) -> FormsView {
    FormsView {
        core: FormView {
            idempotency_key: form_token(track_id, "core"),
        },
        genre: FormView {
            idempotency_key: form_token(track_id, "genre"),
        },
        identifier: FormView {
            idempotency_key: form_token(track_id, "identifier"),
        },
        enrichment: FormView {
            idempotency_key: form_token(track_id, "enrichment"),
        },
    }
}

fn is_htmx(headers: &HeaderMap) -> bool {
    headers
        .get("HX-Request")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

fn form_error_status(headers: &HeaderMap, status: StatusCode) -> StatusCode {
    // HTMX does not swap ordinary 4xx responses by default. Return the
    // rendered fragment with 200 for browser form errors so validation and
    // supersession conflicts are visible; non-HTMX clients retain 4xx semantics.
    if is_htmx(headers) && status.is_client_error() {
        StatusCode::OK
    } else {
        status
    }
}

fn origin_authority(origin: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = origin.split_once("://")?;
    if !matches!(scheme, "http" | "https")
        || rest.contains('@')
        || rest.chars().any(char::is_whitespace)
    {
        return None;
    }
    let mut parts = rest.splitn(2, '/');
    let authority = parts.next().unwrap_or_default();
    if parts.next().is_some_and(|path| !path.is_empty()) || authority.is_empty() {
        return None;
    }
    Some((scheme, authority))
}

fn normalized_authority(scheme: &str, authority: &str) -> String {
    let authority = authority.to_ascii_lowercase();
    match scheme {
        "http" => authority
            .strip_suffix(":80")
            .unwrap_or(&authority)
            .to_string(),
        "https" => authority
            .strip_suffix(":443")
            .unwrap_or(&authority)
            .to_string(),
        _ => authority,
    }
}

/// Require a browser's explicit same-origin POST. The main integrator should
/// additionally apply its Instance authority allowlist, as for MusicBrainz
/// actions, when that shared guard is available.
fn require_same_origin(headers: &HeaderMap) -> Result<(), Response> {
    let same_origin = headers
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("same-origin"));
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let permitted = origin
        .zip(host)
        .and_then(|(origin, host)| {
            let (scheme, authority) = origin_authority(origin)?;
            (normalized_authority(scheme, authority) == normalized_authority(scheme, host))
                .then_some(())
        })
        .is_some();
    if !same_origin || !permitted {
        return Err((
            StatusCode::FORBIDDEN,
            "explicit same-origin User action required",
        )
            .into_response());
    }
    Ok(())
}

fn error_response(error: CorrectionError) -> Response {
    let status = error.status();
    if matches!(error, CorrectionError::Internal(_)) {
        tracing::error!(?error, "Metadata Correction request failed");
        (status, "failed to store Metadata Correction").into_response()
    } else {
        (status, error.to_string()).into_response()
    }
}

async fn build_view(
    pool: &SqlitePool,
    host: &HostRow,
    track_id: i64,
    notice: String,
    error: String,
) -> Result<CorrectionPageView, CorrectionError> {
    let track = sqlx::query_as::<_, PageTrackRow>(
        "SELECT t.title, t.album_id, a.title AS album_title, t.normalized_identity_key, \
                preferred.identity_diagnostic, preferred.path AS preferred_path, t.genre AS legacy_genre \
         FROM tracks t JOIN albums a ON a.id = t.album_id \
         LEFT JOIN media_files preferred \
           ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id \
         WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| internal(error.into(), "failed to load correction Track"))?
    .ok_or_else(|| CorrectionError::NotFound(format!("Track {track_id} does not exist")))?;

    let artist_names = sqlx::query_as::<_, (String,)>(
        "SELECT ar.name FROM track_artists ta JOIN artists ar ON ar.id = ta.artist_id \
         WHERE ta.track_id = ? ORDER BY ta.position, ar.id",
    )
    .bind(track_id)
    .fetch_all(pool)
    .await
    .map_err(|error| internal(error.into(), "failed to load correction Artists"))?
    .into_iter()
    .map(|row| row.0)
    .collect::<Vec<_>>()
    .join(", ");
    let mut original_genres = sqlx::query_as::<_, (String,)>(
        "SELECT normalized_value FROM track_genres WHERE track_id = ? ORDER BY normalized_value",
    )
    .bind(track_id)
    .fetch_all(pool)
    .await
    .map_err(|error| internal(error.into(), "failed to load correction genres"))?
    .into_iter()
    .map(|row| row.0)
    .collect::<Vec<_>>();
    let has_usable_relation = original_genres
        .iter()
        .any(|genre| stored_genre(genre).is_some());
    if !has_usable_relation && let Some(legacy) = track.legacy_genre.as_deref() {
        // Keep the unknown relation visible while also exposing the legacy
        // value that the effective policy actually uses as fallback.
        original_genres.push(format!("legacy fallback: {legacy}"));
    }
    let original_identifiers = sqlx::query_as::<_, PageIdentifierRow>(
        "SELECT o.identifier_kind, o.value, o.is_valid, o.validation_error, o.media_file_id, \
                mf.identifier_version \
         FROM media_file_identifier_observations o \
         JOIN media_files mf ON mf.id = o.media_file_id \
         WHERE mf.track_id = ? \
         ORDER BY o.identifier_kind, o.media_file_id, o.value_order",
    )
    .bind(track_id)
    .fetch_all(pool)
    .await
    .map_err(|error| internal(error.into(), "failed to load correction identifiers"))?;
    let enrichment = sqlx::query_as::<_, PageEnrichmentRow>(
        "SELECT e.analyzer_name, e.analyzer_version, e.source_media_file_id, \
                e.source_media_file_path, t.preferred_media_file_id \
         FROM tracks t LEFT JOIN track_enrichment e ON e.track_id = t.id WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_one(pool)
    .await
    .map_err(|error| internal(error.into(), "failed to load correction Enrichment"))?;
    let enrichment = match enrichment.analyzer_name {
        Some(name) => {
            let version = enrichment
                .analyzer_version
                .unwrap_or_else(|| "unknown version".into());
            let source = enrichment
                .source_media_file_id
                .map_or_else(|| "unknown source".to_string(), |id| id.to_string());
            let currency = if enrichment.source_media_file_id == enrichment.preferred_media_file_id
            {
                "current"
            } else {
                "stale"
            };
            format!(
                "{currency} — {name} {version}; source Media File {source}; path {}",
                enrichment
                    .source_media_file_path
                    .unwrap_or_else(|| "unknown".into())
            )
        }
        None => "Not present; absence is neutral and no analysis is started".to_string(),
    };
    let effective = load_effective_metadata(pool, host.id, track_id)
        .await
        .map_err(|error| internal(error, "failed to load effective corrected Metadata"))?
        .ok_or_else(|| CorrectionError::NotFound(format!("Track {track_id} does not exist")))?;
    let history = sqlx::query_as::<_, HistoryRow>(
        "SELECT c.id, c.field, c.value_key, c.operation, c.source, c.raw_value, \
                c.normalized_value, u.display_name AS user_name, c.supersedes_id, c.created_at \
         FROM metadata_corrections c JOIN users u ON u.id = c.user_id \
         WHERE c.track_id = ? ORDER BY c.id DESC LIMIT ?",
    )
    .bind(track_id)
    .bind(HISTORY_LIMIT)
    .fetch_all(pool)
    .await
    .map_err(|error| internal(error.into(), "failed to load correction history"))?;

    Ok(CorrectionPageView {
        track_id,
        album_id: track.album_id,
        original_title: track.title,
        original_artist_names: artist_names,
        original_album_title: track.album_title,
        original_genres: original_genres.join(", "),
        identity_key: track
            .normalized_identity_key
            .unwrap_or_else(|| "Not present (unchanged)".to_string()),
        core_diagnostic: track
            .identity_diagnostic
            .unwrap_or_else(|| "No preferred-Media-File diagnostic".to_string()),
        preferred_path: track
            .preferred_path
            .unwrap_or_else(|| "Unavailable".to_string()),
        identifiers: effective
            .identifiers
            .iter()
            .map(|row| IdentifierView {
                kind: row.kind.clone(),
                value: row.value.clone(),
                valid: row.valid,
                source: row.source.clone(),
                correction_id: row.correction_id,
                media_file_id: row.media_file_id,
            })
            .collect(),
        effective,
        original_identifiers: original_identifiers
            .into_iter()
            .map(|row| OriginalIdentifierView {
                kind: row.identifier_kind,
                value: row.value,
                valid: row.is_valid,
                validation_error: row.validation_error.unwrap_or_default(),
                media_file_id: row.media_file_id,
                identifier_version: row.identifier_version,
            })
            .collect(),
        enrichment,
        history: history
            .into_iter()
            .map(|row| HistoryView {
                id: row.id,
                field: row.field,
                value_key: row.value_key,
                operation: row.operation,
                source: row.source,
                raw_value: row.raw_value,
                normalized_value: row.normalized_value,
                user_name: row.user_name,
                supersedes_id: row.supersedes_id,
                created_at: row.created_at,
            })
            .collect(),
        forms: forms(track_id),
        notice,
        error,
    })
}

fn render_view(
    host: &HostRow,
    headers: &HeaderMap,
    view: CorrectionPageView,
    status: StatusCode,
) -> Result<Response, Response> {
    let template = CorrectionTemplate {
        host_name: &host.display_name,
        htmx: is_htmx(headers),
        view,
    };
    let html = template.render().map_err(|error| {
        error_response(internal(
            anyhow!(error).context("failed to render Metadata Correction"),
            "failed to render Metadata Correction",
        ))
    })?;
    Ok((status, Html(html)).into_response())
}

/// Self-contained correction routes. The main integrator can merge this router
/// into the application router; no shared handler signatures are required.
pub fn router<S>(pool: SqlitePool) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route(
            "/metadata/corrections/:track_id",
            get(correction_page).post(submit_correction),
        )
        .layer(Extension(pool))
}

/// GET /metadata/corrections/:track_id (wired by the main integrator).
pub async fn correction_page(
    Extension(pool): Extension<SqlitePool>,
    Path(track_id): Path<i64>,
    Query(query): Query<CorrectionPageQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let host = load_host(&pool)
        .await
        .map_err(|error| error_response(internal(error, "failed to load Host")))?;
    let notice = if query.saved.as_deref() == Some("1") {
        "Correction stored. Original evidence and Track Identity are unchanged.".to_string()
    } else {
        String::new()
    };
    let view = build_view(&pool, &host, track_id, notice, String::new())
        .await
        .map_err(error_response)?;
    render_view(&host, &headers, view, StatusCode::OK)
}

/// POST /metadata/corrections/:track_id (wired by the main integrator).
pub async fn submit_correction(
    Extension(pool): Extension<SqlitePool>,
    Path(track_id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<CorrectionForm>,
) -> Result<Response, Response> {
    require_same_origin(&headers)?;
    let host = load_host(&pool)
        .await
        .map_err(|error| error_response(internal(error, "failed to load Host")))?;
    let parsed = (|| {
        let field = CorrectionField::parse(form.field.as_deref().unwrap_or(""))
            .ok_or_else(|| invalid("unknown correction field"))?;
        let operation = CorrectionOperation::parse(form.operation.as_deref().unwrap_or("set"))
            .ok_or_else(|| invalid("unknown correction operation"))?;
        Ok::<CorrectionInput, CorrectionError>(CorrectionInput {
            track_id,
            user_id: host.id,
            field,
            value_key: form.value_key.clone(),
            operation,
            source: form
                .source
                .clone()
                .unwrap_or_else(|| "manual-review".to_string()),
            raw_value: form.raw_value.clone().unwrap_or_default(),
            idempotency_key: form.idempotency_key.clone().unwrap_or_default(),
            supersede: matches!(form.supersede.as_deref(), Some("true" | "on")),
        })
    })();
    let input = match parsed {
        Ok(input) => input,
        Err(error) => {
            let view = build_view(&pool, &host, track_id, String::new(), error.to_string())
                .await
                .map_err(error_response)?;
            let status = form_error_status(&headers, error.status());
            return render_view(&host, &headers, view, status);
        }
    };
    match store_correction(&pool, &input).await {
        Ok(outcome) => {
            if is_htmx(&headers) {
                let notice = if outcome.created {
                    "Correction stored; original evidence and Track Identity are unchanged."
                } else {
                    "This correction was already stored; no duplicate was created."
                };
                let view = build_view(&pool, &host, track_id, notice.to_string(), String::new())
                    .await
                    .map_err(error_response)?;
                render_view(&host, &headers, view, StatusCode::OK)
            } else {
                Ok(
                    Redirect::to(&format!("/metadata/corrections/{track_id}?saved=1"))
                        .into_response(),
                )
            }
        }
        Err(error) => {
            let status = form_error_status(&headers, error.status());
            if matches!(error, CorrectionError::Internal(_)) {
                return Err(error_response(error));
            }
            let view = build_view(&pool, &host, track_id, String::new(), error.to_string())
                .await
                .map_err(error_response)?;
            render_view(&host, &headers, view, status)
        }
    }
}

#[cfg(test)]
#[path = "corrections/tests.rs"]
mod tests;
