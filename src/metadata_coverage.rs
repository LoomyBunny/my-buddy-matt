//! Offline, read-only Metadata Coverage for available logical Tracks.
//!
//! The denominator is a Track with a current Preferred Media File that still
//! belongs to that Track. Percentages describe presence, not quality or
//! recommendation eligibility. In particular, optional Enrichment, explicit
//! verification, and listening history remain neutral when absent.
//!
//! The router exposes this report at `/metadata` with the AppState's SQLite
//! pool supplied through an `axum::Extension` layer.

pub mod corrections;

use anyhow::{Context, Result, anyhow};
use askama::Template;
use axum::{
    Extension,
    extract::Query,
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
};
use serde::Deserialize;
use sqlx::{FromRow, SqlitePool};

const DETAIL_PAGE_SIZE: usize = 25;
const ARTIST_DISPLAY_LIMIT: i64 = 6;
const INVALID_EXAMPLE_LIMIT: i64 = 3;

/// All coverage flags are set-based. The single bind is the relevant User for
/// Full Listens and per-User corrections; MusicBrainz verification is explicitly
/// persisted global state. Pending/incomplete identifier observations are
/// quarantined and excluded unless a User explicitly supplies a correction.
fn coverage_cte() -> String {
    let correction_cte = corrections::CORRECTION_CTE;
    format!(
        r#"
WITH {correction_cte},
current_identifier_observations AS (
    SELECT mf.track_id, o.*
    FROM media_files mf
    JOIN media_file_identifier_observations o ON o.media_file_id = mf.id
    WHERE mf.identifier_version = 1
),
effective_identifier_observations AS (
    SELECT cio.track_id, cio.media_file_id, cio.tag_format, cio.namespace,
           cio.value_order, cio.identifier_kind, cio.value, cio.is_valid,
           cio.validation_error
    FROM current_identifier_observations cio
    WHERE NOT EXISTS (
        SELECT 1 FROM current_corrections c
        WHERE c.track_id = cio.track_id AND c.field = 'identifier'
          AND c.value_key = cio.identifier_kind
    )
    UNION ALL
    SELECT c.track_id, 0 AS media_file_id, 'metadata-correction' AS tag_format,
           'metadata_corrections' AS namespace, 0 AS value_order,
           c.value_key AS identifier_kind, c.normalized_value AS value,
           1 AS is_valid, NULL AS validation_error
    FROM current_corrections c
    WHERE c.field = 'identifier' AND c.operation = 'set'
),
identifier_conflicts AS (
    SELECT track_id, identifier_kind
    FROM current_identifier_observations
    WHERE is_valid = 1
      AND identifier_kind IN (
        'recording', 'release_track', 'release', 'release_group', 'work',
        'isrc', 'barcode', 'acoustid', 'acoustid_fingerprint'
      )
    GROUP BY track_id, identifier_kind
    HAVING COUNT(DISTINCT CASE
      WHEN identifier_kind IN (
        'recording', 'release_track', 'release', 'release_group', 'work', 'acoustid'
      ) THEN lower(value)
      WHEN identifier_kind = 'isrc' THEN upper(replace(value, '-', ''))
      ELSE value
    END) > 1
),
effective_identifier_conflicts AS (
    SELECT track_id, identifier_kind
    FROM effective_identifier_observations
    WHERE is_valid = 1
      AND identifier_kind IN (
        'recording', 'release_track', 'release', 'release_group', 'work',
        'isrc', 'barcode', 'acoustid', 'acoustid_fingerprint'
      )
    GROUP BY track_id, identifier_kind
    HAVING COUNT(DISTINCT CASE
      WHEN identifier_kind IN (
        'recording', 'release_track', 'release', 'release_group', 'work', 'acoustid'
      ) THEN lower(value)
      WHEN identifier_kind = 'isrc' THEN upper(replace(value, '-', ''))
      ELSE value
    END) > 1
),
ordered_artist_observations AS (
    SELECT * FROM current_identifier_observations
    WHERE is_valid = 1 AND identifier_kind = 'artist'
    ORDER BY track_id, media_file_id, tag_format, namespace, value_order
),
artist_sequences AS (
    SELECT track_id, media_file_id, tag_format, namespace,
           group_concat(lower(value), char(31)) AS sequence
    FROM ordered_artist_observations
    GROUP BY track_id, media_file_id, tag_format, namespace
),
artist_conflicts AS (
    SELECT track_id FROM artist_sequences
    GROUP BY track_id HAVING COUNT(DISTINCT sequence) > 1
),
effective_ordered_artist_observations AS (
    SELECT * FROM effective_identifier_observations
    WHERE is_valid = 1 AND identifier_kind = 'artist'
    ORDER BY track_id, media_file_id, tag_format, namespace, value_order
),
effective_artist_sequences AS (
    SELECT track_id, media_file_id, tag_format, namespace,
           group_concat(lower(value), char(31)) AS sequence
    FROM effective_ordered_artist_observations
    GROUP BY track_id, media_file_id, tag_format, namespace
),
effective_artist_conflicts AS (
    SELECT track_id FROM effective_artist_sequences
    GROUP BY track_id HAVING COUNT(DISTINCT sequence) > 1
),
ordered_genre_observations AS (
    SELECT mf.track_id, mf.id AS media_file_id, mg.position, mg.normalized_value
    FROM media_files mf
    JOIN media_file_genres mg ON mg.media_file_id = mf.id
    WHERE mf.genres_version = 1
    ORDER BY mf.track_id, mf.id, mg.position
),
genre_sequences AS (
    SELECT track_id, media_file_id,
           group_concat(normalized_value, char(31)) AS sequence
    FROM ordered_genre_observations
    GROUP BY track_id, media_file_id
),
genre_conflicts AS (
    SELECT track_id FROM genre_sequences
    GROUP BY track_id HAVING COUNT(DISTINCT sequence) > 1
),
effective_core AS (
    SELECT t.id,
      COALESCE((
        SELECT CASE c.operation WHEN 'set' THEN c.display_value ELSE '' END
        FROM current_corrections c
        WHERE c.track_id = t.id AND c.field = 'title'
      ), t.title) AS title,
      COALESCE((
        SELECT CASE c.operation WHEN 'set' THEN c.display_value ELSE '' END
        FROM current_corrections c
        WHERE c.track_id = t.id AND c.field = 'album_title'
      ), a.title) AS album_title,
      COALESCE((
        SELECT CASE c.operation WHEN 'set' THEN c.display_value ELSE '' END
        FROM current_corrections c
        WHERE c.track_id = t.id AND c.field = 'artist_names'
      ), '') AS artist_names,
      EXISTS(
        SELECT 1 FROM current_corrections c
        WHERE c.track_id = t.id AND c.field = 'artist_names'
      ) AS has_artist_correction
    FROM tracks t JOIN albums a ON a.id = t.album_id
),
track_coverage AS (
    SELECT
      t.id,
      ec.title,
      t.title AS original_title,
      t.album_id,
      ec.album_title,
      a.title AS original_album_title,
      ec.artist_names AS corrected_artist_names,
      ec.has_artist_correction,
      preferred.id AS preferred_media_file_id,
      preferred.path AS preferred_path,
      (t.normalized_identity_key IS NOT NULL) AS identity_key_present,
      EXISTS(
        SELECT 1 FROM media_files mf
        WHERE mf.track_id = t.id AND mf.identity_diagnostic IS NOT NULL
          AND trim(mf.identity_diagnostic) <> ''
      ) AS has_core_diagnostic,
      CASE WHEN t.normalized_identity_key IS NOT NULL
        AND trim(ec.title) <> '' AND trim(ec.album_title) <> ''
        AND (CASE WHEN ec.has_artist_correction THEN trim(ec.artist_names) <> ''
          ELSE EXISTS (
            SELECT 1 FROM track_artists ta
            JOIN artists ar ON ar.id = ta.artist_id
            WHERE ta.track_id = t.id AND trim(ar.name) <> ''
          ) AND NOT EXISTS (
            SELECT 1 FROM track_artists ta
            JOIN artists ar ON ar.id = ta.artist_id
            WHERE ta.track_id = t.id AND trim(ar.name) = ''
          ) END)
      THEN 1 ELSE 0 END AS core_complete,
      EXISTS (
        SELECT 1 FROM effective_track_genres eg WHERE eg.track_id = t.id
      ) AS has_usable_genre,
      EXISTS (
        SELECT 1 FROM genre_conflicts gc WHERE gc.track_id = t.id
      ) AS has_genre_conflict,
      EXISTS (
        SELECT 1 FROM effective_identifier_observations cio
        WHERE cio.track_id = t.id AND cio.is_valid = 1
          AND cio.identifier_kind <> 'unparsed' AND trim(cio.value) <> ''
      ) AS has_valid_identifier,
      EXISTS (
        SELECT 1 FROM media_files mf
        WHERE mf.track_id = t.id AND mf.identifier_version = 0
      ) AS identifier_import_pending,
      EXISTS (
        SELECT 1 FROM media_files mf
        WHERE mf.track_id = t.id AND mf.identifier_version >= 2
      ) AS identifier_import_incomplete,
      (SELECT COUNT(*) FROM effective_identifier_observations cio
       WHERE cio.track_id = t.id AND cio.is_valid = 0) AS invalid_identifier_count,
      (SELECT COUNT(*) FROM current_identifier_observations cio
       WHERE cio.track_id = t.id AND cio.is_valid = 0) AS original_invalid_identifier_count,
      (EXISTS (SELECT 1 FROM effective_identifier_conflicts ic WHERE ic.track_id = t.id)
        OR EXISTS (SELECT 1 FROM effective_artist_conflicts ac WHERE ac.track_id = t.id)
      ) AS has_identifier_conflict,
      (EXISTS (SELECT 1 FROM identifier_conflicts ic WHERE ic.track_id = t.id)
        OR EXISTS (SELECT 1 FROM artist_conflicts ac WHERE ac.track_id = t.id)
      ) AS has_original_identifier_conflict,
      EXISTS(SELECT 1 FROM current_corrections c WHERE c.track_id = t.id) AS has_corrections,
      COALESCE((
        SELECT c.display_value FROM current_corrections c
        WHERE c.track_id = t.id AND c.field = 'enrichment_note'
          AND c.operation = 'set'
      ), '') AS enrichment_review_note,
      tv.state AS track_verification_state,
      av.state AS album_verification_state,
      CASE WHEN tv.state = 'confirmed' AND av.state = 'confirmed'
        THEN 1 ELSE 0 END AS musicbrainz_confirmed,
      any_e.source_media_file_id AS enrichment_source_media_file_id,
      e.analyzer_name AS enrichment_analyzer_name,
      e.analyzer_version AS enrichment_analyzer_version,
      CASE WHEN e.track_id IS NOT NULL THEN 1 ELSE 0 END AS current_enrichment,
      CASE WHEN any_e.track_id IS NOT NULL AND e.track_id IS NULL
        THEN 1 ELSE 0 END AS stale_enrichment,
      (SELECT COUNT(*) FROM track_full_listens fl
       WHERE fl.track_id = t.id
         AND fl.user_id = (SELECT id FROM request_user)) AS full_listen_count
    FROM tracks t
    JOIN albums a ON a.id = t.album_id
    JOIN effective_core ec ON ec.id = t.id
    JOIN media_files preferred
      ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id
    LEFT JOIN musicbrainz_track_verifications tv
      ON tv.track_id = t.id AND tv.album_id = t.album_id
    LEFT JOIN musicbrainz_album_verifications av ON av.album_id = t.album_id
    LEFT JOIN track_enrichment e
      ON e.track_id = t.id AND e.source_media_file_id = preferred.id
    LEFT JOIN track_enrichment any_e ON any_e.track_id = t.id
)
"#
    )
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetadataQuery {
    issue: Option<String>,
    after: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Issue {
    All,
    Core,
    Genres,
    Identifiers,
    Verification,
    Enrichment,
    Listens,
    Conflicts,
}

impl Issue {
    fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Core => "core",
            Self::Genres => "genres",
            Self::Identifiers => "identifiers",
            Self::Verification => "verification",
            Self::Enrichment => "enrichment",
            Self::Listens => "listens",
            Self::Conflicts => "conflicts",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "All coverage gaps and conflicts",
            Self::Core => {
                "Incomplete core title/Artist/Album Tags or retained identity diagnostics"
            }
            Self::Genres => "Missing usable normalized genres or conflicting genre sequences",
            Self::Identifiers => "Identifier gaps, quarantine, and conflicts",
            Self::Verification => "Tracks without explicitly confirmed MusicBrainz verification",
            Self::Enrichment => "Missing or stale current sonic Enrichment",
            Self::Listens => "Tracks without a Full Listen for this User",
            Self::Conflicts => "Core, genre, identifier, Enrichment, and verification conflicts",
        }
    }

    fn review_label(self) -> &'static str {
        match self {
            Self::All => "Tracks with anything to review",
            Self::Core => "Missing or conflicting Track Metadata",
            Self::Genres => "Missing or conflicting genres",
            Self::Identifiers => "Missing or conflicting codes and IDs",
            Self::Verification => "MusicBrainz checks not confirmed",
            Self::Enrichment => "Missing or outdated sonic Enrichment",
            Self::Listens => "Tracks without a Full Listen",
            Self::Conflicts => "Conflicts to review",
        }
    }

    fn predicate(self) -> &'static str {
        match self {
            Self::All => {
                "NOT tc.core_complete OR NOT tc.has_usable_genre OR tc.has_genre_conflict
                 OR NOT tc.has_valid_identifier OR tc.identifier_import_pending
                 OR tc.identifier_import_incomplete OR tc.invalid_identifier_count > 0
                 OR tc.original_invalid_identifier_count > 0
                 OR tc.has_identifier_conflict OR tc.has_original_identifier_conflict
                 OR tc.has_core_diagnostic OR NOT tc.musicbrainz_confirmed
                 OR NOT tc.current_enrichment OR tc.full_listen_count = 0"
            }
            Self::Core => "NOT tc.core_complete OR tc.has_core_diagnostic",
            Self::Genres => "NOT tc.has_usable_genre OR tc.has_genre_conflict",
            Self::Identifiers => {
                "NOT tc.has_valid_identifier OR tc.identifier_import_pending
                 OR tc.identifier_import_incomplete OR tc.invalid_identifier_count > 0
                 OR tc.original_invalid_identifier_count > 0
                 OR tc.has_identifier_conflict OR tc.has_original_identifier_conflict"
            }
            Self::Verification => "NOT tc.musicbrainz_confirmed",
            Self::Enrichment => "NOT tc.current_enrichment",
            Self::Listens => "tc.full_listen_count = 0",
            Self::Conflicts => {
                "tc.invalid_identifier_count > 0 OR tc.original_invalid_identifier_count > 0
                 OR tc.has_identifier_conflict OR tc.has_original_identifier_conflict
                 OR tc.has_genre_conflict
                 OR tc.has_core_diagnostic OR tc.stale_enrichment
                 OR tc.identifier_import_pending OR tc.identifier_import_incomplete
                 OR tc.track_verification_state = 'conflict'
                 OR tc.album_verification_state = 'conflict'"
            }
        }
    }
}

impl std::str::FromStr for Issue {
    type Err = ();

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "all" => Ok(Self::All),
            "core" => Ok(Self::Core),
            "genres" => Ok(Self::Genres),
            "identifiers" => Ok(Self::Identifiers),
            "verification" => Ok(Self::Verification),
            "enrichment" => Ok(Self::Enrichment),
            "listens" => Ok(Self::Listens),
            "conflicts" => Ok(Self::Conflicts),
            _ => Err(()),
        }
    }
}

#[derive(Debug, FromRow)]
struct Host {
    id: i64,
    display_name: String,
}

#[derive(Debug, FromRow)]
struct SummaryRow {
    available_tracks: i64,
    unavailable_tracks: i64,
    core_complete: i64,
    core_diagnostic_tracks: i64,
    usable_genres: i64,
    valid_identifiers: i64,
    confirmed_musicbrainz: i64,
    current_enrichment: i64,
    with_full_listens: i64,
    all_matching: i64,
    core_matching: i64,
    genres_matching: i64,
    identifiers_matching: i64,
    verification_matching: i64,
    enrichment_matching: i64,
    listens_matching: i64,
    conflicts_matching: i64,
    stale_enrichment: i64,
    identifier_import_pending: i64,
    identifier_import_incomplete: i64,
    invalid_identifier_tracks: i64,
    identifier_conflict_tracks: i64,
    original_identifier_conflict_tracks: i64,
    genre_conflict_tracks: i64,
    corrected_tracks: i64,
    verification_candidate_tracks: i64,
    verification_rejected_tracks: i64,
    verification_conflict_tracks: i64,
}

#[derive(Debug)]
struct CoverageMetric {
    key: &'static str,
    label: &'static str,
    description: &'static str,
    covered: i64,
    not_covered: i64,
    total: i64,
    percentage: String,
}

impl CoverageMetric {
    fn new(
        key: &'static str,
        label: &'static str,
        description: &'static str,
        covered: i64,
        total: i64,
    ) -> Self {
        let percentage = if total == 0 {
            "—".to_string()
        } else {
            format!("{:.1}%", covered as f64 * 100.0 / total as f64)
        };
        Self {
            key,
            label,
            description,
            covered,
            not_covered: total - covered,
            total,
            percentage,
        }
    }
}

#[derive(Debug)]
struct ProvenanceView {
    core_diagnostic_tracks: i64,
    stale_enrichment: i64,
    identifier_import_pending: i64,
    identifier_import_incomplete: i64,
    invalid_identifier_tracks: i64,
    identifier_conflict_tracks: i64,
    original_identifier_conflict_tracks: i64,
    genre_conflict_tracks: i64,
    corrected_tracks: i64,
    verification_candidate_tracks: i64,
    verification_rejected_tracks: i64,
    verification_conflict_tracks: i64,
}

#[derive(Debug, FromRow)]
struct DetailRow {
    id: i64,
    title: String,
    album_id: i64,
    album_title: String,
    preferred_media_file_id: i64,
    preferred_path: String,
    core_complete: bool,
    identity_key_present: bool,
    has_core_diagnostic: bool,
    has_usable_genre: bool,
    has_genre_conflict: bool,
    has_valid_identifier: bool,
    identifier_import_pending: bool,
    identifier_import_incomplete: bool,
    invalid_identifier_count: i64,
    original_invalid_identifier_count: i64,
    has_identifier_conflict: bool,
    has_original_identifier_conflict: bool,
    has_corrections: bool,
    enrichment_review_note: String,
    track_verification_state: Option<String>,
    album_verification_state: Option<String>,
    musicbrainz_confirmed: bool,
    enrichment_source_media_file_id: Option<i64>,
    enrichment_analyzer_name: Option<String>,
    enrichment_analyzer_version: Option<String>,
    current_enrichment: bool,
    stale_enrichment: bool,
    full_listen_count: i64,
    artist_names: String,
    artist_credit_count: i64,
    identifier_conflict_kinds: String,
    invalid_identifier_examples: String,
}

#[derive(Debug)]
struct DetailView {
    id: i64,
    title: String,
    artist_names: String,
    artist_credit_count: i64,
    album_id: i64,
    album_title: String,
    preferred_path: String,
    metadata_notes: Vec<String>,
    verification: String,
    enrichment: String,
    full_listen_count: i64,
}

impl From<DetailRow> for DetailView {
    fn from(row: DetailRow) -> Self {
        let mut metadata_notes = Vec::new();
        if !row.core_complete {
            metadata_notes.push(
                "Core Tags incomplete: normalized Track Identity is absent or an effective display field is blank; filename/Unknown fallbacks are not complete Tags.".to_string(),
            );
        }
        if !row.identity_key_present {
            metadata_notes.push(
                "Track Identity is absent; display corrections never repair or re-key identity."
                    .to_string(),
            );
        }
        if row.has_core_diagnostic {
            metadata_notes.push(
                "At least one Media File retains a core Tag identity diagnostic; review it without automatic re-keying. Raw per-file core conflict comparison is not retained by the current scanner.".to_string(),
            );
        }
        if row.has_corrections {
            metadata_notes.push(
                "A per-User corrected overlay is active; original values and provenance remain available in correction review.".to_string(),
            );
        }
        if row.has_genre_conflict {
            metadata_notes.push(
                "Current Media Files declare different normalized genre sequences; review the conflict without automatic merging or exclusion.".to_string(),
            );
        }
        if !row.has_usable_genre {
            metadata_notes.push(
                "No usable normalized genre; blank and 'unknown' values remain visible but do not count.".to_string(),
            );
        }
        if !row.has_valid_identifier {
            metadata_notes.push("No valid current declared external identifier.".to_string());
        }
        if row.identifier_import_pending {
            metadata_notes.push(
                "Identifier import is pending on at least one Media File; its observations are not current coverage.".to_string(),
            );
        }
        if row.identifier_import_incomplete {
            metadata_notes.push(
                "Identifier import is incomplete on at least one Media File; retained observations are quarantined.".to_string(),
            );
        }
        if row.invalid_identifier_count > 0 {
            let mut note = format!(
                "{} invalid current identifier observation(s)",
                row.invalid_identifier_count
            );
            if !row.invalid_identifier_examples.is_empty() {
                note.push_str(&format!(
                    "; up to {INVALID_EXAMPLE_LIMIT} examples: {}",
                    row.invalid_identifier_examples
                ));
            }
            metadata_notes.push(note);
        }
        if row.has_identifier_conflict {
            metadata_notes.push(format!(
                "Conflicting current Track-level declarations (effective after corrections): {}. Open correction review or the Album's MusicBrainz evidence for values and Album-level checks.",
                row.identifier_conflict_kinds
            ));
        } else if row.has_original_identifier_conflict {
            metadata_notes.push(
                "Original identifier conflict is retained as provenance; the effective corrected declarations no longer conflict.".to_string(),
            );
        }
        if row.original_invalid_identifier_count > row.invalid_identifier_count {
            metadata_notes.push(
                "Original invalid identifier evidence is retained; corrected effective coverage excludes the overridden kind.".to_string(),
            );
        }

        let verification = if row.musicbrainz_confirmed {
            "Confirmed (Album and Track)".to_string()
        } else {
            match (
                row.track_verification_state.as_deref(),
                row.album_verification_state.as_deref(),
            ) {
                (None, None) => "Not explicitly verified".to_string(),
                (track, album) => format!(
                    "Track: {}; Album: {}",
                    track.unwrap_or("no Track row"),
                    album.unwrap_or("no Album row")
                ),
            }
        };
        let mut enrichment = if row.current_enrichment {
            format!(
                "Current — {} {}",
                row.enrichment_analyzer_name
                    .as_deref()
                    .unwrap_or("unknown analyzer"),
                row.enrichment_analyzer_version
                    .as_deref()
                    .unwrap_or("unknown version")
            )
        } else if row.stale_enrichment {
            format!(
                "Stale — source Media File {}; current Preferred Media File {}",
                row.enrichment_source_media_file_id
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| "unknown".to_string()),
                row.preferred_media_file_id
            )
        } else {
            "Not present".to_string()
        };
        if !row.enrichment_review_note.is_empty() {
            enrichment.push_str(&format!("; review note: {}", row.enrichment_review_note));
        }

        Self {
            id: row.id,
            title: row.title,
            artist_names: row.artist_names,
            artist_credit_count: row.artist_credit_count,
            album_id: row.album_id,
            album_title: row.album_title,
            preferred_path: row.preferred_path,
            metadata_notes,
            verification,
            enrichment,
            full_listen_count: row.full_listen_count,
        }
    }
}

#[derive(Debug)]
struct DetailsView {
    rows: Vec<DetailView>,
    total_matching: i64,
    showing: usize,
    has_more: bool,
    next_url: Option<String>,
    first_url: String,
    after: Option<i64>,
}

#[derive(Debug)]
struct ReviewIssue {
    key: &'static str,
    label: &'static str,
    count: i64,
}

impl ReviewIssue {
    fn new(issue: Issue, count: i64) -> Self {
        Self {
            key: issue.as_str(),
            label: issue.review_label(),
            count,
        }
    }
}

#[derive(Debug)]
struct MetadataReport {
    available_tracks: i64,
    unavailable_tracks: i64,
    correction_policy: &'static str,
    metrics: Vec<CoverageMetric>,
    provenance: ProvenanceView,
    review_issues: Vec<ReviewIssue>,
    selected_issue: Issue,
    details: DetailsView,
    details_requested: bool,
}

#[derive(Template)]
#[template(path = "metadata_coverage.html")]
struct MetadataTemplate<'a> {
    host_name: &'a str,
    htmx: bool,
    report: MetadataReport,
}

/// Server-rendered offline page. The main router supplies the pool with an
/// Extension layer so this module does not depend on the shared AppState.
pub async fn page(
    Extension(pool): Extension<SqlitePool>,
    Query(query): Query<MetadataQuery>,
    headers: HeaderMap,
) -> std::result::Result<Html<String>, Response> {
    // A bare /metadata visit is a concise issue summary and does not execute
    // the detail query. An issue or keyset cursor explicitly requests details.
    let details_requested = query.issue.is_some() || query.after.is_some();
    let issue = query
        .issue
        .as_deref()
        .unwrap_or("all")
        .parse::<Issue>()
        .map_err(|_| bad_request("unknown metadata coverage view"))?;
    if query.after.is_some_and(|after| after < 0) {
        return Err(bad_request("after must be a non-negative Track ID"));
    }

    let host = load_host(&pool).await.map_err(internal_error)?;
    let report = load_report_with_details(&pool, host.id, issue, query.after, details_requested)
        .await
        .map_err(internal_error)?;
    let template = MetadataTemplate {
        host_name: &host.display_name,
        htmx: is_htmx(&headers),
        report,
    };
    template.render().map(Html).map_err(|error| {
        internal_error(anyhow!(error).context("failed to render Metadata Coverage"))
    })
}

async fn load_host(pool: &SqlitePool) -> Result<Host> {
    sqlx::query_as::<_, Host>("SELECT id, display_name FROM users WHERE role = 'host'")
        .fetch_optional(pool)
        .await
        .context("failed to load Host for Metadata Coverage")?
        .ok_or_else(|| anyhow!("Host User does not exist"))
}

#[cfg(test)]
async fn load_report(
    pool: &SqlitePool,
    user_id: i64,
    issue: Issue,
    after: Option<i64>,
) -> Result<MetadataReport> {
    load_report_with_details(pool, user_id, issue, after, true).await
}

async fn load_report_with_details(
    pool: &SqlitePool,
    user_id: i64,
    issue: Issue,
    after: Option<i64>,
    include_details: bool,
) -> Result<MetadataReport> {
    // The summary uses one aggregate query. Explicitly requested details add
    // one bounded query, independent of the number of Tracks; no per-Track
    // lookup is performed while constructing the report.
    let coverage_cte = coverage_cte();
    let all_predicate = Issue::All.predicate();
    let core_predicate = Issue::Core.predicate();
    let genres_predicate = Issue::Genres.predicate();
    let identifiers_predicate = Issue::Identifiers.predicate();
    let verification_predicate = Issue::Verification.predicate();
    let enrichment_predicate = Issue::Enrichment.predicate();
    let listens_predicate = Issue::Listens.predicate();
    let conflicts_predicate = Issue::Conflicts.predicate();
    let summary_sql = format!(
        "{coverage_cte}\
         SELECT COUNT(*) AS available_tracks, \
           (SELECT COUNT(*) FROM tracks t WHERE NOT EXISTS ( \
             SELECT 1 FROM media_files mf \
             WHERE mf.id = t.preferred_media_file_id AND mf.track_id = t.id \
           )) AS unavailable_tracks, \
           COALESCE(SUM(tc.core_complete), 0) AS core_complete, \
            COALESCE(SUM(CASE WHEN tc.has_core_diagnostic THEN 1 ELSE 0 END), 0) AS core_diagnostic_tracks, \
           COALESCE(SUM(CASE WHEN tc.has_usable_genre THEN 1 ELSE 0 END), 0) AS usable_genres, \
           COALESCE(SUM(CASE WHEN tc.has_valid_identifier THEN 1 ELSE 0 END), 0) AS valid_identifiers, \
           COALESCE(SUM(tc.musicbrainz_confirmed), 0) AS confirmed_musicbrainz, \
           COALESCE(SUM(tc.current_enrichment), 0) AS current_enrichment, \
           COALESCE(SUM(CASE WHEN tc.full_listen_count > 0 THEN 1 ELSE 0 END), 0) AS with_full_listens, \
           COALESCE(SUM(CASE WHEN ({all_predicate}) THEN 1 ELSE 0 END), 0) AS all_matching, \
           COALESCE(SUM(CASE WHEN ({core_predicate}) THEN 1 ELSE 0 END), 0) AS core_matching, \
           COALESCE(SUM(CASE WHEN ({genres_predicate}) THEN 1 ELSE 0 END), 0) AS genres_matching, \
           COALESCE(SUM(CASE WHEN ({identifiers_predicate}) THEN 1 ELSE 0 END), 0) AS identifiers_matching, \
           COALESCE(SUM(CASE WHEN ({verification_predicate}) THEN 1 ELSE 0 END), 0) AS verification_matching, \
           COALESCE(SUM(CASE WHEN ({enrichment_predicate}) THEN 1 ELSE 0 END), 0) AS enrichment_matching, \
           COALESCE(SUM(CASE WHEN ({listens_predicate}) THEN 1 ELSE 0 END), 0) AS listens_matching, \
           COALESCE(SUM(CASE WHEN ({conflicts_predicate}) THEN 1 ELSE 0 END), 0) AS conflicts_matching, \
           COALESCE(SUM(tc.stale_enrichment), 0) AS stale_enrichment, \
           COALESCE(SUM(CASE WHEN tc.identifier_import_pending THEN 1 ELSE 0 END), 0) AS identifier_import_pending, \
           COALESCE(SUM(CASE WHEN tc.identifier_import_incomplete THEN 1 ELSE 0 END), 0) AS identifier_import_incomplete, \
           COALESCE(SUM(CASE WHEN tc.invalid_identifier_count > 0 THEN 1 ELSE 0 END), 0) AS invalid_identifier_tracks, \
           COALESCE(SUM(CASE WHEN tc.has_identifier_conflict THEN 1 ELSE 0 END), 0) AS identifier_conflict_tracks, \
            COALESCE(SUM(CASE WHEN tc.has_original_identifier_conflict THEN 1 ELSE 0 END), 0) AS original_identifier_conflict_tracks, \
            COALESCE(SUM(CASE WHEN tc.has_genre_conflict THEN 1 ELSE 0 END), 0) AS genre_conflict_tracks, \
            COALESCE(SUM(CASE WHEN tc.has_corrections THEN 1 ELSE 0 END), 0) AS corrected_tracks, \
           COALESCE(SUM(CASE WHEN tc.track_verification_state = 'candidate' OR tc.album_verification_state = 'candidate' THEN 1 ELSE 0 END), 0) AS verification_candidate_tracks, \
           COALESCE(SUM(CASE WHEN tc.track_verification_state = 'rejected' OR tc.album_verification_state = 'rejected' THEN 1 ELSE 0 END), 0) AS verification_rejected_tracks, \
           COALESCE(SUM(CASE WHEN tc.track_verification_state = 'conflict' OR tc.album_verification_state = 'conflict' THEN 1 ELSE 0 END), 0) AS verification_conflict_tracks \
         FROM track_coverage tc"
    );
    let summary = sqlx::query_as::<_, SummaryRow>(&summary_sql)
        .bind(user_id)
        .fetch_one(pool)
        .await
        .context("failed to aggregate Metadata Coverage")?;

    let predicate = issue.predicate();
    let total_matching = match issue {
        Issue::All => summary.all_matching,
        Issue::Core => summary.core_matching,
        Issue::Genres => summary.genres_matching,
        Issue::Identifiers => summary.identifiers_matching,
        Issue::Verification => summary.verification_matching,
        Issue::Enrichment => summary.enrichment_matching,
        Issue::Listens => summary.listens_matching,
        Issue::Conflicts => summary.conflicts_matching,
    };

    let details = if include_details {
        let detail_sql = format!(
            "{coverage_cte}\
         SELECT tc.*, \
           CASE WHEN tc.has_artist_correction THEN tc.corrected_artist_names \
              ELSE COALESCE((SELECT group_concat(name, ', ') FROM ( \
             SELECT ar.name AS name FROM track_artists ta \
             JOIN artists ar ON ar.id = ta.artist_id \
             WHERE ta.track_id = tc.id ORDER BY ta.position, ar.id LIMIT {ARTIST_DISPLAY_LIMIT} \
           )), '') END AS artist_names, \
           (SELECT COUNT(*) FROM track_artists ta WHERE ta.track_id = tc.id) AS artist_credit_count, \
           COALESCE((SELECT group_concat(identifier_kind, ', ') FROM ( \
             SELECT ic.identifier_kind FROM effective_identifier_conflicts ic WHERE ic.track_id = tc.id \
             UNION SELECT 'artist' WHERE EXISTS ( \
               SELECT 1 FROM effective_artist_conflicts ac WHERE ac.track_id = tc.id \
             ) ORDER BY identifier_kind \
           )), '') AS identifier_conflict_kinds, \
           COALESCE((SELECT group_concat(example, '; ') FROM ( \
             SELECT cio.identifier_kind || ' ' || quote(cio.value) || \
               COALESCE(': ' || cio.validation_error, '') AS example \
             FROM effective_identifier_observations cio \
             WHERE cio.track_id = tc.id AND cio.is_valid = 0 \
             ORDER BY cio.media_file_id, cio.value_order LIMIT {INVALID_EXAMPLE_LIMIT} \
           )), '') AS invalid_identifier_examples \
         FROM track_coverage tc WHERE ({predicate})"
        );
        let mut detail_sql = detail_sql;
        if after.is_some() {
            detail_sql.push_str(" AND tc.id > ?");
        }
        detail_sql.push_str(&format!(" ORDER BY tc.id LIMIT {}", DETAIL_PAGE_SIZE + 1));
        let mut detail_query = sqlx::query_as::<_, DetailRow>(&detail_sql).bind(user_id);
        if let Some(after) = after {
            detail_query = detail_query.bind(after);
        }
        let mut rows = detail_query
            .fetch_all(pool)
            .await
            .context("failed to load bounded Metadata Coverage details")?;
        let has_more = rows.len() > DETAIL_PAGE_SIZE;
        rows.truncate(DETAIL_PAGE_SIZE);
        let next_url = if has_more {
            rows.last().map(|row| {
                format!(
                    "/metadata?issue={}&after={}#details",
                    issue.as_str(),
                    row.id
                )
            })
        } else {
            None
        };
        let showing = rows.len();
        DetailsView {
            rows: rows.into_iter().map(DetailView::from).collect(),
            total_matching,
            showing,
            has_more,
            next_url,
            first_url: format!("/metadata?issue={}#details", issue.as_str()),
            after,
        }
    } else {
        DetailsView {
            rows: Vec::new(),
            total_matching,
            showing: 0,
            has_more: false,
            next_url: None,
            first_url: format!("/metadata?issue={}#details", issue.as_str()),
            after,
        }
    };

    let total = summary.available_tracks;
    let metrics = vec![
        CoverageMetric::new(
            "core",
            "Complete core title/Artist/Album Tags",
            "Normalized Track Identity exists and effective corrected title, Album, and Artist display values are nonblank; identity itself is never re-keyed.",
            summary.core_complete,
            total,
        ),
        CoverageMetric::new(
            "genres",
            "Usable normalized genres",
            "At least one effective per-User normalized Track genre other than blank or 'unknown'; clear/missing values remain neutral.",
            summary.usable_genres,
            total,
        ),
        CoverageMetric::new(
            "identifiers",
            "Valid declared external identifiers",
            "At least one valid effective declaration from a complete current import or an explicit correction; declarations remain advisory and never verify identity.",
            summary.valid_identifiers,
            total,
        ),
        CoverageMetric::new(
            "verification",
            "Explicitly confirmed MusicBrainz verification",
            "Both persisted Album and Track verification states are 'confirmed'; candidates and declarations do not count.",
            summary.confirmed_musicbrainz,
            total,
        ),
        CoverageMetric::new(
            "enrichment",
            "Current sonic Enrichment",
            "Enrichment source Media File ID equals the Track's current Preferred Media File ID; stale rows do not count.",
            summary.current_enrichment,
            total,
        ),
        CoverageMetric::new(
            "listens",
            "At least one Full Listen for this User",
            "Actual track_full_listens rows for the relevant Host User; absence is neutral listening history.",
            summary.with_full_listens,
            total,
        ),
    ];
    let review_issues = vec![
        ReviewIssue::new(Issue::All, summary.all_matching),
        ReviewIssue::new(Issue::Core, summary.core_matching),
        ReviewIssue::new(Issue::Genres, summary.genres_matching),
        ReviewIssue::new(Issue::Identifiers, summary.identifiers_matching),
        ReviewIssue::new(Issue::Conflicts, summary.conflicts_matching),
        ReviewIssue::new(Issue::Verification, summary.verification_matching),
        ReviewIssue::new(Issue::Enrichment, summary.enrichment_matching),
        ReviewIssue::new(Issue::Listens, summary.listens_matching),
    ];

    Ok(MetadataReport {
        available_tracks: summary.available_tracks,
        unavailable_tracks: summary.unavailable_tracks,
        correction_policy: corrections::CORRECTED_METADATA_POLICY_VERSION,
        metrics,
        review_issues,
        provenance: ProvenanceView {
            core_diagnostic_tracks: summary.core_diagnostic_tracks,
            stale_enrichment: summary.stale_enrichment,
            identifier_import_pending: summary.identifier_import_pending,
            identifier_import_incomplete: summary.identifier_import_incomplete,
            invalid_identifier_tracks: summary.invalid_identifier_tracks,
            identifier_conflict_tracks: summary.identifier_conflict_tracks,
            original_identifier_conflict_tracks: summary.original_identifier_conflict_tracks,
            genre_conflict_tracks: summary.genre_conflict_tracks,
            corrected_tracks: summary.corrected_tracks,
            verification_candidate_tracks: summary.verification_candidate_tracks,
            verification_rejected_tracks: summary.verification_rejected_tracks,
            verification_conflict_tracks: summary.verification_conflict_tracks,
        },
        selected_issue: issue,
        details,
        details_requested: include_details,
    })
}

fn is_htmx(headers: &HeaderMap) -> bool {
    headers
        .get("HX-Request")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

fn bad_request(message: &'static str) -> Response {
    (StatusCode::BAD_REQUEST, message).into_response()
}

fn internal_error(error: anyhow::Error) -> Response {
    tracing::error!(?error, "Metadata Coverage request failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "failed to load offline Metadata Coverage",
    )
        .into_response()
}

#[cfg(test)]
#[path = "metadata_coverage/tests.rs"]
mod tests;
