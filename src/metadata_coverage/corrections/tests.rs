use super::*;
use crate::mixes::SummaryFeatures;
use axum::body::to_bytes;
use axum::http::HeaderValue;
use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Column, Row, TypeInfo, ValueRef};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const RECORDING_A: &str = "11111111-1111-4111-8111-111111111111";
const RECORDING_B: &str = "22222222-2222-4222-8222-222222222222";
const RECORDING_C: &str = "33333333-3333-4333-8333-333333333333";

struct Fixture {
    _temp: TempDir,
    db_path: PathBuf,
    pool: SqlitePool,
    host_id: i64,
    member_id: i64,
    track_id: i64,
}

impl Fixture {
    async fn new() -> Self {
        std::fs::create_dir_all("/tmp/opencode").unwrap();
        let temp = tempfile::tempdir_in("/tmp/opencode").unwrap();
        let db_path = temp.path().join("corrections.db");
        let pool = open_pool(&db_path).await;
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let host_id = sqlx::query("INSERT INTO users (display_name, role) VALUES ('Host', 'host')")
            .execute(&pool)
            .await
            .unwrap()
            .last_insert_rowid();
        let member_id =
            sqlx::query("INSERT INTO users (display_name, role) VALUES ('Member', 'member')")
                .execute(&pool)
                .await
                .unwrap()
                .last_insert_rowid();
        let artist_id = sqlx::query("INSERT INTO artists (name) VALUES ('Original Artist')")
            .execute(&pool)
            .await
            .unwrap()
            .last_insert_rowid();
        let album_id =
            sqlx::query("INSERT INTO albums (title, album_artist_id) VALUES ('Original Album', ?)")
                .bind(artist_id)
                .execute(&pool)
                .await
                .unwrap()
                .last_insert_rowid();
        let track_id = sqlx::query(
            "INSERT INTO tracks \
             (preferred_media_file_id, normalized_identity_key, title, album_id, genre, duration_ms) \
             VALUES (NULL, 'v1|original', 'Original Title', ?, 'Rock', 1000)",
        )
        .bind(album_id)
        .execute(&pool)
        .await
        .unwrap()
        .last_insert_rowid();
        sqlx::query("INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)")
            .bind(track_id)
            .bind(artist_id)
            .execute(&pool)
            .await
            .unwrap();
        let media_file_id = add_media(&pool, track_id, "original.flac", "Rock", "rock").await;
        let other_media_id = add_media(&pool, track_id, "other.ogg", "Jazz", "jazz").await;
        sqlx::query("UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?")
            .bind(media_file_id)
            .bind(track_id)
            .execute(&pool)
            .await
            .unwrap();
        for (position, raw, normalized) in [(0, "Rock", "rock"), (1, "Unknown", "unknown")] {
            sqlx::query(
                "INSERT INTO media_file_genres \
                 (media_file_id, position, raw_value, normalized_value, source) \
                 VALUES (?, ?, ?, ?, 'embedded-tag')",
            )
            .bind(media_file_id)
            .bind(position)
            .bind(raw)
            .bind(normalized)
            .execute(&pool)
            .await
            .unwrap();
        }
        // The second encoding deliberately declares a different sequence. The
        // Track-level union remains the original scanner-owned relation.
        sqlx::query(
            "INSERT INTO media_file_genres \
             (media_file_id, position, raw_value, normalized_value, source) \
             VALUES (?, 0, 'Jazz', 'jazz', 'embedded-tag')",
        )
        .bind(other_media_id)
        .execute(&pool)
        .await
        .unwrap();
        for normalized in ["rock", "unknown"] {
            sqlx::query(
                "INSERT INTO track_genres (track_id, normalized_value, source) \
                 VALUES (?, ?, 'embedded-tag')",
            )
            .bind(track_id)
            .bind(normalized)
            .execute(&pool)
            .await
            .unwrap();
        }
        for (order, value) in [(0, RECORDING_A), (1, RECORDING_B)] {
            observe(&pool, media_file_id, order, value).await;
        }
        sqlx::query(
            "INSERT INTO track_enrichment \
             (track_id, analyzer_name, analyzer_version, source_media_file_id, \
              source_media_file_path, source_sha256, bpm, musical_key, energy, lufs) \
             VALUES (?, 'essentia', '2.1-beta6', ?, 'original.flac', ?, 120.0, 'C major', 0.5, -14.0)",
        )
        .bind(track_id)
        .bind(media_file_id)
        .bind("b".repeat(64))
        .execute(&pool)
        .await
        .unwrap();
        let mix_id = sqlx::query(
            "INSERT INTO mixes \
             (user_id, mix_type, theme, generation_key, selection_inputs_json, weights_json) \
             VALUES (?, 'discovery', 'rock', 'protected-mix', '{}', '{}')",
        )
        .bind(host_id)
        .execute(&pool)
        .await
        .unwrap()
        .last_insert_rowid();
        sqlx::query(
            "INSERT INTO mix_tracks \
             (mix_id, position, track_id, score, snapshot_title, snapshot_artist_names, \
              snapshot_album_title, snapshot_genres_display, snapshot_bpm, snapshot_musical_key, \
              snapshot_energy, snapshot_lufs, snapshot_duration_ms) \
             VALUES (?, 0, ?, 0.25, 'Original Title', 'Original Artist', 'Original Album', \
                     'rock', 120.0, 'C major', 0.5, -14.0, 1000)",
        )
        .bind(mix_id)
        .bind(track_id)
        .execute(&pool)
        .await
        .unwrap();
        add_listen(
            &pool,
            host_id,
            track_id,
            album_id,
            media_file_id,
            "track-session",
            "track-playback",
            None,
        )
        .await;
        add_listen(
            &pool,
            host_id,
            track_id,
            album_id,
            media_file_id,
            "mix-session",
            "mix-playback",
            Some(mix_id),
        )
        .await;
        Self {
            _temp: temp,
            db_path,
            pool,
            host_id,
            member_id,
            track_id,
        }
    }

    async fn reopen(&self) -> SqlitePool {
        let pool = open_pool(&self.db_path).await;
        // Running the migrator again proves that 0017 is restart/idempotency
        // safe and does not rebuild any protected table.
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }
}

async fn open_pool(path: &Path) -> SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap()
}

async fn add_media(
    pool: &SqlitePool,
    track_id: i64,
    path: &str,
    raw: &str,
    normalized: &str,
) -> i64 {
    let id = sqlx::query(
        "INSERT INTO media_files \
         (track_id, path, file_size, modified_ns, fidelity_rank, genres_version, \
          identifier_version, content_sha256) VALUES (?, ?, 100, 200, 0, 1, 1, ?)",
    )
    .bind(track_id)
    .bind(path)
    .bind("a".repeat(64))
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid();
    // Keep the helper's raw/normalized arguments meaningful for callers while
    // the actual genre rows are inserted explicitly in the fixture.
    let _ = (raw, normalized);
    id
}

async fn observe(pool: &SqlitePool, media_file_id: i64, order: i64, value: &str) {
    sqlx::query(
        "INSERT INTO media_file_identifier_observations \
         (media_file_id, value_order, tag_format, namespace, key, value, value_hex, \
          identifier_kind, is_valid, validation_error, file_size, modified_ns, \
          content_sha256, scanned_at) \
         VALUES (?, ?, 'VorbisComments', 'VorbisComments', 'TEST', ?, '00', \
                 'recording', 1, NULL, 100, 200, ?, '2026-12-27T00:00:00Z')",
    )
    .bind(media_file_id)
    .bind(order)
    .bind(value)
    .bind("a".repeat(64))
    .execute(pool)
    .await
    .unwrap();
}

async fn observe_invalid(
    pool: &SqlitePool,
    media_file_id: i64,
    order: i64,
    kind: &str,
    value: &str,
) {
    sqlx::query(
        "INSERT INTO media_file_identifier_observations \
         (media_file_id, value_order, tag_format, namespace, key, value, value_hex, \
          identifier_kind, is_valid, validation_error, file_size, modified_ns, \
          content_sha256, scanned_at) \
         VALUES (?, ?, 'VorbisComments', 'VorbisComments', 'TEST', ?, '00', \
                 ?, 0, 'malformed test identifier', 100, 200, ?, '2026-12-27T00:00:00Z')",
    )
    .bind(media_file_id)
    .bind(order)
    .bind(value)
    .bind(kind)
    .bind("a".repeat(64))
    .execute(pool)
    .await
    .unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn add_listen(
    pool: &SqlitePool,
    user_id: i64,
    track_id: i64,
    album_id: i64,
    media_file_id: i64,
    session_id: &str,
    playback_id: &str,
    mix_id: Option<i64>,
) {
    let selection_kind = if mix_id.is_some() { "mix" } else { "track" };
    sqlx::query(
        "INSERT INTO playback_sessions \
         (user_id, id, selection_kind, selected_track_id, selected_mix_id, selection_title, \
          starting_track_id, starting_track_playback_id, starting_track_title, \
          starting_track_artist_names, started_at, metadata_hash) \
         VALUES (?, ?, ?, ?, ?, 'Original Title', ?, ?, 'Original Title', 'Original Artist', \
                 '2026-12-27T00:00:00Z', ?)",
    )
    .bind(user_id)
    .bind(session_id)
    .bind(selection_kind)
    .bind(if mix_id.is_none() {
        Some(track_id)
    } else {
        None
    })
    .bind(mix_id)
    .bind(track_id)
    .bind(playback_id)
    .bind(format!("hash-{session_id}"))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO track_full_listens \
         (user_id, session_id, track_playback_id, track_id, album_id, media_file_id, \
          track_title, track_artist_names, album_title, media_file_path, duration_ms, \
          reported_duration_ms, duration_source, listened_ms, position_ms, crossed_at, request_hash) \
         VALUES (?, ?, ?, ?, ?, ?, 'Original Title', 'Original Artist', 'Original Album', \
                 'original.flac', 1000, 1000, 'library', 500, 500, '2026-12-27T00:01:00Z', ?)",
    )
    .bind(user_id)
    .bind(session_id)
    .bind(playback_id)
    .bind(track_id)
    .bind(album_id)
    .bind(media_file_id)
    .bind(format!("request-{playback_id}"))
    .execute(pool)
    .await
    .unwrap();
}

fn input(
    fixture: &Fixture,
    field: CorrectionField,
    value_key: Option<&str>,
    operation: CorrectionOperation,
    raw: &str,
    key: &str,
    supersede: bool,
) -> CorrectionInput {
    CorrectionInput {
        track_id: fixture.track_id,
        user_id: fixture.host_id,
        field,
        value_key: value_key.map(str::to_string),
        operation,
        source: "manual-review".to_string(),
        raw_value: raw.to_string(),
        idempotency_key: key.to_string(),
        supersede,
    }
}

fn row_snapshot(row: &sqlx::sqlite::SqliteRow) -> BTreeMap<String, Value> {
    let mut result = BTreeMap::new();
    for column in row.columns() {
        let name = column.name().to_string();
        let ordinal = column.ordinal();
        let raw = row.try_get_raw(ordinal).unwrap();
        if raw.is_null() {
            result.insert(name, Value::Null);
            continue;
        }
        let value = match raw.type_info().name() {
            "INTEGER" | "INT" | "BOOLEAN" => Value::from(row.try_get::<i64, _>(ordinal).unwrap()),
            "REAL" | "FLOAT" | "DOUBLE" | "NUMERIC" => {
                Value::from(row.try_get::<f64, _>(ordinal).unwrap())
            }
            "BLOB" => {
                let bytes = row.try_get::<Vec<u8>, _>(ordinal).unwrap();
                Value::String(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
            }
            _ => Value::String(row.try_get::<String, _>(ordinal).unwrap()),
        };
        result.insert(name, value);
    }
    result
}

async fn protected_snapshot(pool: &SqlitePool) -> BTreeMap<String, String> {
    // SELECT * is intentional: preservation covers every current and future
    // column, including identity diagnostics, timestamps, Mix snapshots, and
    // the session/mix-track rows from which Mix Plays are derived.
    let tables = [
        ("artists", "id"),
        ("albums", "id"),
        ("tracks", "id"),
        ("media_files", "id"),
        ("track_artists", "track_id, position, artist_id"),
        ("track_genres", "track_id, normalized_value"),
        ("media_file_genres", "media_file_id, position"),
        (
            "media_file_identifier_observations",
            "media_file_id, value_order",
        ),
        ("track_enrichment", "track_id"),
        ("playback_sessions", "user_id, id"),
        ("track_full_listens", "id"),
        ("mixes", "id"),
        ("mix_tracks", "mix_id, position"),
        ("recommendation_feedback", "id"),
        ("musicbrainz_album_verifications", "album_id"),
        ("musicbrainz_track_verifications", "album_id, track_id"),
    ];
    let mut result = BTreeMap::new();
    for (table, order) in tables {
        let rows = sqlx::query(&format!("SELECT * FROM {table} ORDER BY {order}"))
            .fetch_all(pool)
            .await
            .unwrap();
        let snapshot = rows.iter().map(row_snapshot).collect::<Vec<_>>();
        result.insert(table.to_string(), serde_json::to_string(&snapshot).unwrap());
    }
    result
}

async fn correction_count(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM metadata_corrections")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn input_revision(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT input_revision FROM up_next_state WHERE id = 1")
        .fetch_one(pool)
        .await
        .unwrap()
}

fn mix_track(track_id: i64) -> MixTrack {
    MixTrack {
        id: track_id,
        title: "Original Title".to_string(),
        artist_names: "Original Artist".to_string(),
        album_id: 1,
        album_title: "Original Album".to_string(),
        duration_ms: 1000,
        duration_display: "0:01".to_string(),
        genres_display: "rock".to_string(),
        bpm_display: "120.0 BPM".to_string(),
        key_display: "C major".to_string(),
        energy_display: "0.500".to_string(),
        lufs_display: "-14.0 LUFS".to_string(),
        score: 0.0,
        score_display: "0.000".to_string(),
        track_url: format!("/tracks/{track_id}/audio"),
        artist_ids: vec![1],
        genres: vec!["rock".to_string()],
        genre_scores: HashMap::from([("rock".to_string(), 0.75)]),
        bpm: Some(120.0),
        musical_key: Some("C major".to_string()),
        energy: Some(0.5),
        lufs: Some(-14.0),
        mean_embedding: None,
        embedding_model_sha256: None,
        summary_features: SummaryFeatures::default(),
        all_full_listens: 2,
        full_listens_30: 2,
        full_listens_90: 2,
        last_full_listen: Some("2026-12-27T00:01:00Z".to_string()),
        base_score: 0.25,
    }
}

#[tokio::test]
async fn provenance_conflicts_idempotency_restart_and_protected_tables() {
    let fixture = Fixture::new().await;
    let pool = &fixture.pool;
    let before = protected_snapshot(pool).await;
    let initial_revision = input_revision(pool).await;

    let title = input(
        &fixture,
        CorrectionField::Title,
        None,
        CorrectionOperation::Set,
        "  Corrected Title  ",
        "title-1",
        false,
    );
    let first = store_correction(pool, &title).await.unwrap();
    assert!(first.created);
    assert_eq!(first.correction.raw_value, "  Corrected Title  ");
    assert_eq!(first.correction.normalized_value, "corrected title");
    assert_eq!(first.correction.display_value, "Corrected Title");
    assert_eq!(first.correction.user_id, fixture.host_id);
    assert!(!first.correction.created_at.is_empty());
    assert_eq!(input_revision(pool).await, initial_revision + 1);
    assert_eq!(
        load_effective_metadata(pool, fixture.host_id, fixture.track_id)
            .await
            .unwrap()
            .unwrap()
            .title,
        "Corrected Title"
    );
    let first_report = crate::metadata_coverage::load_report(
        pool,
        fixture.host_id,
        crate::metadata_coverage::Issue::All,
        None,
    )
    .await
    .unwrap();
    assert_eq!(first_report.details.rows[0].title, "Corrected Title");

    let fingerprint = correction_fingerprint(pool, fixture.host_id).await.unwrap();
    let retry = store_correction(pool, &title).await.unwrap();
    assert!(!retry.created);
    assert_eq!(retry.correction.id, first.correction.id);
    assert_eq!(correction_count(pool).await, 1);
    assert_eq!(input_revision(pool).await, initial_revision + 1);
    assert_eq!(
        correction_fingerprint(pool, fixture.host_id).await.unwrap(),
        fingerprint
    );

    let conflicting = input(
        &fixture,
        CorrectionField::Title,
        None,
        CorrectionOperation::Set,
        "Conflicting Title",
        "title-2",
        false,
    );
    assert!(matches!(
        store_correction(pool, &conflicting).await,
        Err(CorrectionError::Conflict(_))
    ));
    assert_eq!(correction_count(pool).await, 1);
    let replacement = input(
        &fixture,
        CorrectionField::Title,
        None,
        CorrectionOperation::Set,
        "Corrected Title",
        "title-2",
        true,
    );
    // Explicitly confirmed same-display provenance is still recorded.
    let same_value = store_correction(pool, &replacement).await.unwrap();
    assert!(same_value.created);
    assert_eq!(
        same_value.correction.supersedes_id,
        Some(first.correction.id)
    );
    let different = input(
        &fixture,
        CorrectionField::Title,
        None,
        CorrectionOperation::Set,
        "A Different Title",
        "title-3",
        true,
    );
    let different = store_correction(pool, &different).await.unwrap();
    assert_eq!(
        different.correction.supersedes_id,
        Some(same_value.correction.id)
    );
    let artist = input(
        &fixture,
        CorrectionField::ArtistNames,
        None,
        CorrectionOperation::Set,
        "Corrected Artist",
        "artist-1",
        false,
    );
    store_correction(pool, &artist).await.unwrap();
    let album = input(
        &fixture,
        CorrectionField::AlbumTitle,
        None,
        CorrectionOperation::Set,
        "Corrected Album",
        "album-1",
        false,
    );
    store_correction(pool, &album).await.unwrap();

    let genre = input(
        &fixture,
        CorrectionField::Genre,
        None,
        CorrectionOperation::Set,
        "  Jazz  ",
        "genre-1",
        false,
    );
    store_correction(pool, &genre).await.unwrap();
    let clear_rock = input(
        &fixture,
        CorrectionField::Genre,
        None,
        CorrectionOperation::Clear,
        "Rock",
        "genre-2",
        false,
    );
    store_correction(pool, &clear_rock).await.unwrap();
    let identifier = input(
        &fixture,
        CorrectionField::Identifier,
        Some("recording"),
        CorrectionOperation::Set,
        RECORDING_C,
        "identifier-1",
        false,
    );
    store_correction(pool, &identifier).await.unwrap();
    let note = input(
        &fixture,
        CorrectionField::EnrichmentNote,
        None,
        CorrectionOperation::Set,
        "Reviewed manually; retain source provenance",
        "note-1",
        false,
    );
    store_correction(pool, &note).await.unwrap();

    let effective = load_effective_metadata(pool, fixture.host_id, fixture.track_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(effective.title, "A Different Title");
    assert_eq!(effective.artist_names, "Corrected Artist");
    assert_eq!(effective.album_title, "Corrected Album");
    assert_eq!(effective.genres, vec!["jazz"]);
    assert_eq!(
        effective.enrichment_note,
        "Reviewed manually; retain source provenance"
    );
    let recording = effective
        .identifiers
        .iter()
        .filter(|row| row.kind == "recording")
        .collect::<Vec<_>>();
    assert_eq!(recording.len(), 1);
    assert_eq!(recording[0].value, RECORDING_C);
    assert!(recording[0].correction_id.is_some());
    let member_effective = load_effective_metadata(pool, fixture.member_id, fixture.track_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(member_effective.title, "Original Title");
    assert_eq!(member_effective.genres, vec!["rock"]);

    // Coverage exposes effective values while retaining original conflict and
    // identity evidence. The original scanner relations are not rewritten.
    let report = crate::metadata_coverage::load_report(
        pool,
        fixture.host_id,
        crate::metadata_coverage::Issue::All,
        None,
    )
    .await
    .unwrap();
    let row = report
        .details
        .rows
        .iter()
        .find(|row| row.id == fixture.track_id)
        .unwrap();
    assert_eq!(row.title, "A Different Title");
    assert!(
        row.metadata_notes
            .join("\n")
            .contains("Original identifier conflict")
    );
    assert!(row.enrichment.contains("Reviewed manually"));
    assert_eq!(report.provenance.original_identifier_conflict_tracks, 1);
    assert_eq!(report.provenance.identifier_conflict_tracks, 0);
    assert_eq!(report.provenance.genre_conflict_tracks, 1);
    assert_eq!(report.provenance.corrected_tracks, 1);

    // Recommendation DTO policy changes display/genres only, never identity,
    // Artist relations, sonic scores, or history fields.
    let mut recommendation = mix_track(fixture.track_id);
    apply_to_recommendation_tracks(
        pool,
        fixture.host_id,
        std::slice::from_mut(&mut recommendation),
    )
    .await
    .unwrap();
    assert_eq!(recommendation.title, "A Different Title");
    assert_eq!(recommendation.artist_names, "Corrected Artist");
    assert_eq!(recommendation.album_title, "Corrected Album");
    assert_eq!(recommendation.genres, vec!["jazz"]);
    assert_eq!(recommendation.artist_ids, vec![1]);
    assert_eq!(recommendation.album_id, 1);
    assert_eq!(recommendation.genre_scores.get("rock"), Some(&0.75));
    assert_eq!(recommendation.all_full_listens, 2);
    assert_eq!(recommendation.base_score, 0.25);
    let mut playable = PlayableTrack {
        id: fixture.track_id,
        title: "Original Title".to_string(),
        artist_names: "Original Artist".to_string(),
        album_id: 1,
        album_title: "Original Album".to_string(),
        duration_ms: 1000,
        url: format!("/tracks/{}", fixture.track_id),
        audio_url: format!("/tracks/{}/audio", fixture.track_id),
        album_placeholder_svg: "original-placeholder".to_string(),
        score: 0.25,
        score_display: "0.250".to_string(),
    };
    apply_to_playable_tracks(pool, fixture.host_id, std::slice::from_mut(&mut playable))
        .await
        .unwrap();
    assert_eq!(playable.title, "A Different Title");
    assert_eq!(playable.artist_names, "Corrected Artist");
    assert_eq!(playable.album_title, "Corrected Album");
    assert_eq!(playable.album_id, 1);
    assert_ne!(playable.album_placeholder_svg, "original-placeholder");
    assert_eq!(playable.score, 0.25);
    let listen_genres = effective_listen_genre_counts(pool, fixture.host_id, None)
        .await
        .unwrap();
    assert_eq!(listen_genres, vec![("jazz".to_string(), 2)]);

    let clear_identifier = input(
        &fixture,
        CorrectionField::Identifier,
        Some("recording"),
        CorrectionOperation::Clear,
        RECORDING_C,
        "identifier-2",
        true,
    );
    store_correction(pool, &clear_identifier).await.unwrap();
    let cleared = load_effective_metadata(pool, fixture.host_id, fixture.track_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !cleared
            .identifiers
            .iter()
            .any(|row| row.kind == "recording")
    );
    let cleared_report = crate::metadata_coverage::load_report(
        pool,
        fixture.host_id,
        crate::metadata_coverage::Issue::Identifiers,
        None,
    )
    .await
    .unwrap();
    let cleared_row = cleared_report
        .details
        .rows
        .iter()
        .find(|row| row.id == fixture.track_id)
        .unwrap();
    assert!(
        cleared_row
            .metadata_notes
            .join("\n")
            .contains("No valid current declared external identifier")
    );

    // Reopen the same unique disposable DB, rerun migrations, and retry the
    // original request. Neither history nor protected rows may change.
    pool.close().await;
    let reopened = fixture.reopen().await;
    let retry_after_restart = store_correction(&reopened, &title).await.unwrap();
    assert!(!retry_after_restart.created);
    assert_eq!(retry_after_restart.correction.id, first.correction.id);
    let after = protected_snapshot(&reopened).await;
    assert_eq!(before, after);
    assert_eq!(
        load_effective_metadata(&reopened, fixture.host_id, fixture.track_id)
            .await
            .unwrap()
            .unwrap()
            .title,
        "A Different Title"
    );
    reopened.close().await;
}

#[tokio::test]
async fn missing_values_are_neutral_and_http_workflow_is_explicit() {
    let fixture = Fixture::new().await;
    let pool = &fixture.pool;
    // A second available Track has no usable genre, identifiers, or Enrichment.
    let artist_id = sqlx::query_scalar::<_, i64>("SELECT id FROM artists LIMIT 1")
        .fetch_one(pool)
        .await
        .unwrap();
    let album_id =
        sqlx::query("INSERT INTO albums (title, album_artist_id) VALUES ('Missing Album', ?)")
            .bind(artist_id)
            .execute(pool)
            .await
            .unwrap()
            .last_insert_rowid();
    let missing_track = sqlx::query(
        "INSERT INTO tracks \
         (preferred_media_file_id, normalized_identity_key, title, album_id, duration_ms) \
         VALUES (NULL, NULL, '', ?, 1000)",
    )
    .bind(album_id)
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid();
    let missing_media = sqlx::query(
        "INSERT INTO media_files \
         (track_id, path, identity_diagnostic, file_size, modified_ns, fidelity_rank, genres_version, identifier_version, content_sha256) \
         VALUES (?, 'missing.flac', 'missing normalized Track identity component(s): title', 100, 200, 0, 1, 1, ?)",
    )
    .bind(missing_track)
    .bind("c".repeat(64))
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid();
    sqlx::query("UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?")
        .bind(missing_media)
        .bind(missing_track)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO track_genres (track_id, normalized_value, source) VALUES (?, 'unknown', 'embedded-tag')")
        .bind(missing_track)
        .execute(pool)
        .await
        .unwrap();
    let missing = load_effective_metadata(pool, fixture.host_id, missing_track)
        .await
        .unwrap()
        .unwrap();
    assert!(missing.genres.is_empty());
    assert!(missing.identifiers.is_empty());
    assert!(missing.enrichment_note.is_empty());
    let mut missing_dto = mix_track(missing_track);
    missing_dto.genres.clear();
    missing_dto.genres_display = "Unknown".to_string();
    apply_to_recommendation_tracks(
        pool,
        fixture.host_id,
        std::slice::from_mut(&mut missing_dto),
    )
    .await
    .unwrap();
    assert_eq!(missing_dto.id, missing_track);
    assert!(missing_dto.genres.is_empty());
    let core_report = crate::metadata_coverage::load_report(
        pool,
        fixture.host_id,
        crate::metadata_coverage::Issue::Core,
        None,
    )
    .await
    .unwrap();
    assert!(
        core_report
            .details
            .rows
            .iter()
            .any(|row| row.id == missing_track)
    );
    assert_eq!(core_report.provenance.core_diagnostic_tracks, 1);

    let pending_media = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM media_files WHERE track_id = ? ORDER BY id LIMIT 1",
    )
    .bind(fixture.track_id)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE media_files SET identifier_version = 0 WHERE id = ?")
        .bind(pending_media)
        .execute(pool)
        .await
        .unwrap();
    observe(pool, pending_media, 9, RECORDING_C).await;

    let page = correction_page(
        Extension(pool.clone()),
        Path(fixture.track_id),
        Query(CorrectionPageQuery { saved: None }),
        HeaderMap::new(),
    )
    .await
    .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let html = response_html(page).await;
    assert!(html.contains("Review Track Metadata"));
    assert!(html.contains("Original and corrected values"));
    assert!(html.contains("Original Title"));
    assert!(html.contains("starts no network request or Enrichment run"));
    assert!(html.contains("pending / quarantined"));
    assert!(html.contains("/metadata/corrections/"));
    assert!(html.contains("Correction history and raw values"));
    assert!(
        html.contains("Open Album verification evidence, raw Tag observations, and attribution")
    );

    let form = CorrectionForm {
        field: Some("title".to_string()),
        value_key: None,
        operation: Some("set".to_string()),
        source: Some("browser-test".to_string()),
        raw_value: Some("Browser Corrected".to_string()),
        idempotency_key: Some("browser-1".to_string()),
        supersede: None,
    };
    let rejected = submit_correction(
        Extension(pool.clone()),
        Path(fixture.track_id),
        HeaderMap::new(),
        Form(form),
    )
    .await
    .unwrap_err();
    assert_eq!(rejected.status(), StatusCode::FORBIDDEN);

    let mut headers = HeaderMap::new();
    headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
    headers.insert(
        header::ORIGIN,
        HeaderValue::from_static("http://localhost:8080"),
    );
    headers.insert(header::HOST, HeaderValue::from_static("localhost:8080"));
    headers.insert("HX-Request", HeaderValue::from_static("true"));
    let form = CorrectionForm {
        field: Some("title".to_string()),
        value_key: None,
        operation: Some("set".to_string()),
        source: Some("browser-test".to_string()),
        raw_value: Some("Browser Corrected".to_string()),
        idempotency_key: Some("browser-1".to_string()),
        supersede: None,
    };
    let response = submit_correction(
        Extension(pool.clone()),
        Path(fixture.track_id),
        headers.clone(),
        Form(form),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let html = response_html(response).await;
    assert!(html.contains("Correction stored"));
    assert!(html.contains("Browser Corrected"));
    assert!(!html.contains("<!doctype html>"));
    assert!(html.contains("browser-test"));

    let retry_form = CorrectionForm {
        field: Some("title".to_string()),
        value_key: None,
        operation: Some("set".to_string()),
        source: Some("browser-test".to_string()),
        raw_value: Some("Browser Corrected".to_string()),
        idempotency_key: Some("browser-1".to_string()),
        supersede: None,
    };
    let response = submit_correction(
        Extension(pool.clone()),
        Path(fixture.track_id),
        headers.clone(),
        Form(retry_form),
    )
    .await
    .unwrap();
    let html = response_html(response).await;
    assert!(html.contains("already stored"));
    assert_eq!(correction_count(pool).await, 1);

    let conflict_form = CorrectionForm {
        field: Some("title".to_string()),
        value_key: None,
        operation: Some("set".to_string()),
        source: Some("browser-test".to_string()),
        raw_value: Some("A conflicting title".to_string()),
        idempotency_key: Some("browser-2".to_string()),
        supersede: None,
    };
    let response = submit_correction(
        Extension(pool.clone()),
        Path(fixture.track_id),
        headers,
        Form(conflict_form),
    )
    .await
    .unwrap();
    // HTMX receives a swappable fragment rather than an invisible 409.
    assert_eq!(response.status(), StatusCode::OK);
    let html = response_html(response).await;
    assert!(html.contains("different current correction"));
    assert!(html.contains("id=\"correction-error\""));
    assert_eq!(correction_count(pool).await, 1);

    let mut plain_headers = HeaderMap::new();
    plain_headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
    plain_headers.insert(
        header::ORIGIN,
        HeaderValue::from_static("http://localhost:8080"),
    );
    plain_headers.insert(header::HOST, HeaderValue::from_static("localhost:8080"));
    let plain_conflict = CorrectionForm {
        field: Some("title".to_string()),
        value_key: None,
        operation: Some("set".to_string()),
        source: Some("browser-test".to_string()),
        raw_value: Some("Another conflicting title".to_string()),
        idempotency_key: Some("browser-3".to_string()),
        supersede: None,
    };
    let response = submit_correction(
        Extension(pool.clone()),
        Path(fixture.track_id),
        plain_headers,
        Form(plain_conflict),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(correction_count(pool).await, 1);
}

async fn response_html(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

async fn add_genre_policy_track(
    pool: &SqlitePool,
    title: &str,
    legacy_genre: Option<&str>,
    stored_genre: Option<&str>,
) -> i64 {
    let artist_id = sqlx::query_scalar::<_, i64>("SELECT id FROM artists ORDER BY id LIMIT 1")
        .fetch_one(pool)
        .await
        .unwrap();
    let album_id = sqlx::query("INSERT INTO albums (title, album_artist_id) VALUES (?, ?)")
        .bind(format!("{title} Album"))
        .bind(artist_id)
        .execute(pool)
        .await
        .unwrap()
        .last_insert_rowid();
    let track_id = sqlx::query(
        "INSERT INTO tracks \
         (preferred_media_file_id, normalized_identity_key, title, album_id, genre, duration_ms) \
         VALUES (NULL, ?, ?, ?, ?, 1000)",
    )
    .bind(format!("v1|{title}"))
    .bind(title)
    .bind(album_id)
    .bind(legacy_genre)
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid();
    sqlx::query("INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)")
        .bind(track_id)
        .bind(artist_id)
        .execute(pool)
        .await
        .unwrap();
    let media_id = add_media(pool, track_id, &format!("{title}.flac"), "", "").await;
    sqlx::query("UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?")
        .bind(media_id)
        .bind(track_id)
        .execute(pool)
        .await
        .unwrap();
    if let Some(genre) = stored_genre {
        sqlx::query(
            "INSERT INTO track_genres (track_id, normalized_value, source) \
             VALUES (?, ?, 'embedded-tag')",
        )
        .bind(track_id)
        .bind(genre)
        .execute(pool)
        .await
        .unwrap();
    }
    track_id
}

#[tokio::test]
async fn genre_policy_matches_sql_for_legacy_values_and_unknown_fallback() {
    let fixture = Fixture::new().await;
    let pool = &fixture.pool;
    let sharp_s = add_genre_policy_track(pool, "Sharp S", None, Some("ß")).await;
    let fallback = add_genre_policy_track(pool, "Fallback", Some("Rock"), Some("unknown")).await;

    let initial = effective_library_genre_counts(pool, fixture.host_id)
        .await
        .unwrap();
    assert!(
        initial
            .iter()
            .any(|(genre, weight)| genre == "rock" && *weight == 2)
    );
    assert!(
        initial
            .iter()
            .any(|(genre, weight)| genre == "ß" && *weight == 1)
    );
    assert_eq!(
        load_effective_metadata(pool, fixture.host_id, fallback)
            .await
            .unwrap()
            .unwrap()
            .genres,
        vec!["rock"]
    );

    let mut clear_sharp_s = input(
        &fixture,
        CorrectionField::Genre,
        None,
        CorrectionOperation::Clear,
        "ß",
        "clear-sharp-s",
        false,
    );
    clear_sharp_s.track_id = sharp_s;
    store_correction(pool, &clear_sharp_s).await.unwrap();
    assert!(
        load_effective_metadata(pool, fixture.host_id, sharp_s)
            .await
            .unwrap()
            .unwrap()
            .genres
            .is_empty()
    );
    let after_clear = effective_library_genre_counts(pool, fixture.host_id)
        .await
        .unwrap();
    assert!(
        !after_clear
            .iter()
            .any(|(genre, _)| genre == "ß" || genre == "ss")
    );

    let mut add_jazz = input(
        &fixture,
        CorrectionField::Genre,
        None,
        CorrectionOperation::Set,
        "Jazz",
        "fallback-jazz",
        false,
    );
    add_jazz.track_id = fallback;
    store_correction(pool, &add_jazz).await.unwrap();
    assert_eq!(
        load_effective_metadata(pool, fixture.host_id, fallback)
            .await
            .unwrap()
            .unwrap()
            .genres,
        vec!["jazz", "rock"]
    );
    let mut clear_fallback_rock = input(
        &fixture,
        CorrectionField::Genre,
        None,
        CorrectionOperation::Clear,
        "Rock",
        "fallback-clear-rock",
        false,
    );
    clear_fallback_rock.track_id = fallback;
    store_correction(pool, &clear_fallback_rock).await.unwrap();
    assert_eq!(
        load_effective_metadata(pool, fixture.host_id, fallback)
            .await
            .unwrap()
            .unwrap()
            .genres,
        vec!["jazz"]
    );
    let final_counts = effective_library_genre_counts(pool, fixture.host_id)
        .await
        .unwrap();
    assert!(
        final_counts
            .iter()
            .any(|(genre, weight)| genre == "jazz" && *weight == 1)
    );
    assert!(
        final_counts
            .iter()
            .any(|(genre, weight)| genre == "rock" && *weight == 1)
    );
    assert!(
        !final_counts
            .iter()
            .any(|(genre, _)| genre == "ß" || genre == "ss")
    );

    let report = crate::metadata_coverage::load_report(
        pool,
        fixture.host_id,
        crate::metadata_coverage::Issue::Genres,
        None,
    )
    .await
    .unwrap();
    let sharp_row = report
        .details
        .rows
        .iter()
        .find(|row| row.id == sharp_s)
        .unwrap();
    assert!(
        sharp_row
            .metadata_notes
            .join("\n")
            .contains("No usable normalized genre")
    );
    assert!(!report.details.rows.iter().any(|row| row.id == fallback));
}

#[tokio::test]
async fn case_only_display_replacement_requires_explicit_supersession() {
    let fixture = Fixture::new().await;
    let pool = &fixture.pool;
    let first = input(
        &fixture,
        CorrectionField::Title,
        None,
        CorrectionOperation::Set,
        "Title",
        "case-first",
        false,
    );
    let first_outcome = store_correction(pool, &first).await.unwrap();
    let case_only = input(
        &fixture,
        CorrectionField::Title,
        None,
        CorrectionOperation::Set,
        "title",
        "case-second",
        false,
    );
    assert!(matches!(
        store_correction(pool, &case_only).await,
        Err(CorrectionError::Conflict(_))
    ));
    assert_eq!(correction_count(pool).await, 1);
    let confirmed = input(
        &fixture,
        CorrectionField::Title,
        None,
        CorrectionOperation::Set,
        "title",
        "case-third",
        true,
    );
    let outcome = store_correction(pool, &confirmed).await.unwrap();
    assert_eq!(outcome.correction.display_value, "title");
    assert_eq!(
        outcome.correction.supersedes_id,
        Some(first_outcome.correction.id)
    );
}

#[tokio::test]
async fn raw_genre_clear_changes_require_explicit_supersession() {
    let fixture = Fixture::new().await;
    let pool = &fixture.pool;
    let track_id = add_genre_policy_track(pool, "Raw Clear", None, Some("ß")).await;
    let mut first = input(
        &fixture,
        CorrectionField::Genre,
        None,
        CorrectionOperation::Clear,
        "ß",
        "raw-clear-first",
        false,
    );
    first.track_id = track_id;
    store_correction(pool, &first).await.unwrap();
    let mut second = input(
        &fixture,
        CorrectionField::Genre,
        None,
        CorrectionOperation::Clear,
        "ss",
        "raw-clear-second",
        false,
    );
    second.track_id = track_id;
    assert!(matches!(
        store_correction(pool, &second).await,
        Err(CorrectionError::Conflict(_))
    ));
    assert_eq!(correction_count(pool).await, 1);
    assert!(
        load_effective_metadata(pool, fixture.host_id, track_id)
            .await
            .unwrap()
            .unwrap()
            .genres
            .is_empty()
    );

    let mut confirmed = input(
        &fixture,
        CorrectionField::Genre,
        None,
        CorrectionOperation::Clear,
        "ss",
        "raw-clear-third",
        true,
    );
    confirmed.track_id = track_id;
    store_correction(pool, &confirmed).await.unwrap();
    // The explicitly confirmed raw-key change is allowed to alter the overlay;
    // it must never happen silently through the rejected second request.
    assert_eq!(
        load_effective_metadata(pool, fixture.host_id, track_id)
            .await
            .unwrap()
            .unwrap()
            .genres,
        vec!["ß"]
    );
}

#[tokio::test]
async fn unicode_legacy_fallback_is_consistent_in_dto_profile_and_review() {
    let fixture = Fixture::new().await;
    let pool = &fixture.pool;
    let track_id =
        add_genre_policy_track(pool, "Unicode Fallback", Some("ß"), Some("unknown")).await;
    let mut dto = mix_track(track_id);
    dto.genres = vec!["ss".to_string()];
    dto.genres_display = "ss".to_string();
    apply_to_recommendation_tracks(pool, fixture.host_id, std::slice::from_mut(&mut dto))
        .await
        .unwrap();
    assert_eq!(dto.genres, vec!["ß"]);
    assert!(
        effective_library_genre_counts(pool, fixture.host_id)
            .await
            .unwrap()
            .iter()
            .any(|(genre, weight)| genre == "ß" && *weight == 1)
    );
    let host = load_host(pool).await.unwrap();
    let view = build_view(pool, &host, track_id, String::new(), String::new())
        .await
        .unwrap();
    assert!(view.original_genres.contains("unknown"));
    assert!(view.original_genres.contains("legacy fallback: ß"));
    assert_eq!(view.effective.genres, vec!["ß"]);
}

#[derive(Clone)]
struct StatefulRouterFixture;

async fn stateful_handler(
    axum::extract::State(_): axum::extract::State<StatefulRouterFixture>,
) -> &'static str {
    "ok"
}

#[tokio::test]
async fn correction_router_merges_into_stateful_app_router() {
    let fixture = Fixture::new().await;
    let _: Router = Router::new()
        .route("/", get(stateful_handler))
        .merge(router(fixture.pool.clone()))
        .with_state(StatefulRouterFixture);
}

#[tokio::test]
async fn prepared_display_policy_uses_the_callers_transaction() {
    let fixture = Fixture::new().await;
    let pool = &fixture.pool;
    let title = input(
        &fixture,
        CorrectionField::Title,
        None,
        CorrectionOperation::Set,
        "Transaction Title",
        "transaction-title",
        false,
    );
    store_correction(pool, &title).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let mut playable = PlayableTrack {
        id: fixture.track_id,
        title: "Original Title".to_string(),
        artist_names: "Original Artist".to_string(),
        album_id: 1,
        album_title: "Original Album".to_string(),
        duration_ms: 1000,
        url: format!("/tracks/{}", fixture.track_id),
        audio_url: format!("/tracks/{}/audio", fixture.track_id),
        album_placeholder_svg: "placeholder".to_string(),
        score: 0.25,
        score_display: "0.250".to_string(),
    };
    apply_to_playable_tracks_tx(
        &mut tx,
        fixture.host_id,
        std::slice::from_mut(&mut playable),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(playable.title, "Transaction Title");
}

#[tokio::test]
async fn original_invalid_identifiers_remain_in_review_filters() {
    let fixture = Fixture::new().await;
    let pool = &fixture.pool;
    let track_id =
        add_genre_policy_track(pool, "Invalid History", Some("Rock"), Some("rock")).await;
    let media_id = sqlx::query_scalar::<_, i64>("SELECT id FROM media_files WHERE track_id = ?")
        .bind(track_id)
        .fetch_one(pool)
        .await
        .unwrap();
    observe(pool, media_id, 0, RECORDING_A).await;
    observe_invalid(pool, media_id, 1, "isrc", "bad").await;
    let mut clear_recording = input(
        &fixture,
        CorrectionField::Identifier,
        Some("recording"),
        CorrectionOperation::Clear,
        RECORDING_A,
        "invalid-history-clear-recording",
        false,
    );
    clear_recording.track_id = track_id;
    store_correction(pool, &clear_recording).await.unwrap();
    let mut correct_isrc = input(
        &fixture,
        CorrectionField::Identifier,
        Some("isrc"),
        CorrectionOperation::Set,
        "USRC-1-23-45678",
        "invalid-history-correct-isrc",
        false,
    );
    correct_isrc.track_id = track_id;
    store_correction(pool, &correct_isrc).await.unwrap();
    for issue in [
        crate::metadata_coverage::Issue::Identifiers,
        crate::metadata_coverage::Issue::Conflicts,
    ] {
        let report = crate::metadata_coverage::load_report(pool, fixture.host_id, issue, None)
            .await
            .unwrap();
        let row = report
            .details
            .rows
            .iter()
            .find(|row| row.id == track_id)
            .unwrap();
        assert!(
            row.metadata_notes
                .join("\n")
                .contains("Original invalid identifier evidence")
        );
    }
}

#[tokio::test]
async fn migration_0017_preserves_populated_pre_correction_tables() {
    let fixture = Fixture::new().await;
    let pool = &fixture.pool;
    let before = protected_snapshot(pool).await;
    // Simulate an existing 1–16 database in this disposable fixture. No
    // protected table is dropped or rewritten; only the new overlay table and
    // its migration history marker are removed before the upgrade rerun.
    sqlx::query("DROP TABLE metadata_corrections")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 17")
        .execute(pool)
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(pool).await.unwrap();
    assert_eq!(protected_snapshot(pool).await, before);
    assert_eq!(correction_count(pool).await, 0);
}

#[tokio::test]
async fn invalid_identifiers_and_idempotency_key_reuse_are_rejected() {
    let fixture = Fixture::new().await;
    let pool = &fixture.pool;
    let malformed = input(
        &fixture,
        CorrectionField::Identifier,
        Some("recording"),
        CorrectionOperation::Set,
        "not-a-uuid",
        "bad-identifier",
        false,
    );
    assert!(matches!(
        store_correction(pool, &malformed).await,
        Err(CorrectionError::Invalid(_))
    ));
    let first = input(
        &fixture,
        CorrectionField::Genre,
        None,
        CorrectionOperation::Set,
        "Rock",
        "shared-key",
        false,
    );
    store_correction(pool, &first).await.unwrap();
    let reused = input(
        &fixture,
        CorrectionField::Genre,
        None,
        CorrectionOperation::Set,
        "Jazz",
        "shared-key",
        false,
    );
    assert!(matches!(
        store_correction(pool, &reused).await,
        Err(CorrectionError::Conflict(_))
    ));
    assert_eq!(correction_count(pool).await, 1);
}
