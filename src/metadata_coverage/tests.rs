use super::*;
use axum::http::header::HeaderValue;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use tempfile::TempDir;

const RECORDING_A: &str = "11111111-1111-4111-8111-111111111111";
const RECORDING_B: &str = "22222222-2222-4222-8222-222222222222";
const RECORDING_C1: &str = "33333333-3333-4333-8333-333333333333";
const RECORDING_C2: &str = "44444444-4444-4444-8444-444444444444";
const RECORDING_OLD: &str = "55555555-5555-4555-8555-555555555555";
const ARTIST_1: &str = "66666666-6666-4666-8666-666666666666";
const ARTIST_2: &str = "77777777-7777-4777-8777-777777777777";
const ARTIST_3: &str = "88888888-8888-4888-8888-888888888888";

#[derive(Clone)]
struct DummyAppState;

struct Fixture {
    _temp: TempDir,
    pool: SqlitePool,
    host_id: i64,
    member_id: i64,
}

impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(temp.path().join("coverage.db"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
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
        Self {
            _temp: temp,
            pool,
            host_id,
            member_id,
        }
    }
}

async fn artist(pool: &SqlitePool, name: &str) -> i64 {
    sqlx::query("INSERT INTO artists (name) VALUES (?) ON CONFLICT(name) DO NOTHING")
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query_scalar("SELECT id FROM artists WHERE name = ?")
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn add_track(
    pool: &SqlitePool,
    title: &str,
    album_title: &str,
    artist_name: &str,
    identity_key: Option<&str>,
) -> (i64, i64) {
    let artist_id = artist(pool, artist_name).await;
    sqlx::query(
        "INSERT INTO albums (title, album_artist_id) VALUES (?, ?) \
         ON CONFLICT(title, album_artist_id) DO NOTHING",
    )
    .bind(album_title)
    .bind(artist_id)
    .execute(pool)
    .await
    .unwrap();
    let album_id: i64 =
        sqlx::query_scalar("SELECT id FROM albums WHERE title = ? AND album_artist_id = ?")
            .bind(album_title)
            .bind(artist_id)
            .fetch_one(pool)
            .await
            .unwrap();
    let track_id = sqlx::query(
        "INSERT INTO tracks \
         (preferred_media_file_id, normalized_identity_key, title, album_id, duration_ms) \
         VALUES (NULL, ?, ?, ?, 180000)",
    )
    .bind(identity_key)
    .bind(title)
    .bind(album_id)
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
    (track_id, album_id)
}

async fn add_media(pool: &SqlitePool, track_id: i64, path: &str, version: i64) -> i64 {
    sqlx::query(
        "INSERT INTO media_files \
         (track_id, path, file_size, modified_ns, fidelity_rank, genres_version, \
          identifier_version, content_sha256) \
         VALUES (?, ?, 100, 200, 0, 1, ?, ?)",
    )
    .bind(track_id)
    .bind(path)
    .bind(version)
    .bind("a".repeat(64))
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid()
}

async fn prefer(pool: &SqlitePool, track_id: i64, media_file_id: i64) {
    sqlx::query("UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?")
        .bind(media_file_id)
        .bind(track_id)
        .execute(pool)
        .await
        .unwrap();
}

async fn add_genre(pool: &SqlitePool, track_id: i64, normalized: &str) {
    sqlx::query(
        "INSERT INTO track_genres (track_id, normalized_value, source) \
         VALUES (?, ?, 'embedded-tag') ON CONFLICT DO NOTHING",
    )
    .bind(track_id)
    .bind(normalized)
    .execute(pool)
    .await
    .unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn observe(
    pool: &SqlitePool,
    media_file_id: i64,
    order: i64,
    kind: &str,
    value: &str,
    valid: bool,
    error: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO media_file_identifier_observations \
         (media_file_id, value_order, tag_format, namespace, key, value, value_hex, \
          identifier_kind, is_valid, validation_error, file_size, modified_ns, \
          content_sha256, scanned_at) \
         VALUES (?, ?, 'VorbisComments', 'VorbisComments', 'TEST', ?, '00', ?, ?, ?, \
                 100, 200, ?, '2026-12-27T00:00:00Z')",
    )
    .bind(media_file_id)
    .bind(order)
    .bind(value)
    .bind(kind)
    .bind(valid)
    .bind(error)
    .bind("a".repeat(64))
    .execute(pool)
    .await
    .unwrap();
}

async fn verify(
    pool: &SqlitePool,
    album_id: i64,
    track_id: i64,
    user_id: i64,
    album_state: &str,
    track_state: &str,
) {
    sqlx::query(
        "INSERT INTO musicbrainz_album_verifications \
         (album_id, user_id, release_mbid, state, evidence_json, source_url, fetched_at, \
          license_class, license_url, modification, redirected) \
         VALUES (?, ?, ?, ?, '{}', '', '2026-12-27T00:00:00Z', 'CC0-1.0', '', 'test', 0)",
    )
    .bind(album_id)
    .bind(user_id)
    .bind(RECORDING_A)
    .bind(album_state)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO musicbrainz_track_verifications \
         (album_id, track_id, release_track_mbid, recording_mbid, state, evidence_json) \
         VALUES (?, ?, NULL, NULL, ?, '{}')",
    )
    .bind(album_id)
    .bind(track_id)
    .bind(track_state)
    .execute(pool)
    .await
    .unwrap();
}

async fn enrich(pool: &SqlitePool, track_id: i64, source_media_file_id: i64) {
    let path: String = sqlx::query_scalar("SELECT path FROM media_files WHERE id = ?")
        .bind(source_media_file_id)
        .fetch_one(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO track_enrichment \
         (track_id, analyzer_name, analyzer_version, source_media_file_id, \
          source_media_file_path, source_sha256) \
         VALUES (?, 'essentia', '2.1-beta6', ?, ?, ?)",
    )
    .bind(track_id)
    .bind(source_media_file_id)
    .bind(path)
    .bind("b".repeat(64))
    .execute(pool)
    .await
    .unwrap();
}

async fn full_listen(pool: &SqlitePool, user_id: i64, track_id: i64, playback_id: &str) {
    let (title, album_id, album_title, media_file_id, path): (
        String,
        i64,
        String,
        Option<i64>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT t.title, t.album_id, a.title, t.preferred_media_file_id, mf.path \
         FROM tracks t JOIN albums a ON a.id = t.album_id \
         LEFT JOIN media_files mf ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id \
         WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let session_id = format!("{user_id}-{playback_id}");
    sqlx::query(
        "INSERT INTO playback_sessions \
         (user_id, id, selection_kind, selection_title, selected_track_id, starting_track_id, \
          starting_track_playback_id, starting_track_title, starting_track_artist_names, \
          started_at, metadata_hash) \
         VALUES (?, ?, 'track', ?, ?, ?, ?, ?, 'Artist', '2026-12-27T00:00:00Z', ?)",
    )
    .bind(user_id)
    .bind(&session_id)
    .bind(&title)
    .bind(track_id)
    .bind(track_id)
    .bind(playback_id)
    .bind(&title)
    .bind(format!("hash-{playback_id}"))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO track_full_listens \
         (user_id, session_id, track_playback_id, track_id, album_id, media_file_id, \
          track_title, track_artist_names, album_title, media_file_path, duration_ms, \
          reported_duration_ms, duration_source, listened_ms, position_ms, crossed_at, request_hash) \
         VALUES (?, ?, ?, ?, ?, ?, ?, 'Artist', ?, ?, 1000, 1000, 'library', 500, 500, \
                 '2026-12-27T00:01:00Z', ?)",
    )
    .bind(user_id)
    .bind(&session_id)
    .bind(playback_id)
    .bind(track_id)
    .bind(album_id)
    .bind(media_file_id)
    .bind(title)
    .bind(album_title)
    .bind(path.unwrap_or_else(|| "unavailable.flac".to_string()))
    .bind(format!("request-{user_id}-{playback_id}"))
    .execute(pool)
    .await
    .unwrap();
}

fn metric<'a>(report: &'a MetadataReport, key: &str) -> &'a CoverageMetric {
    report
        .metrics
        .iter()
        .find(|metric| metric.key == key)
        .unwrap()
}

#[tokio::test]
async fn realistic_coverage_uses_current_states_and_relevant_user() {
    let fixture = Fixture::new().await;
    let pool = &fixture.pool;
    let _: axum::Router<std::sync::Arc<DummyAppState>> = axum::Router::new().route(
        "/metadata",
        axum::routing::get(page).layer(Extension(pool.clone())),
    );

    // Fully covered available Track.
    let (a, album_a) = add_track(pool, "A", "Album A", "Artist A", Some("v1|a")).await;
    let media_a = add_media(pool, a, "a.flac", 1).await;
    prefer(pool, a, media_a).await;
    add_genre(pool, a, "rock").await;
    add_genre(pool, a, "unknown").await;
    observe(pool, media_a, 0, "recording", RECORDING_A, true, None).await;
    verify(pool, album_a, a, fixture.host_id, "confirmed", "confirmed").await;
    enrich(pool, a, media_a).await;
    full_listen(pool, fixture.host_id, a, "host-a").await;

    // Filename/Unknown fallbacks, quarantined old evidence, album-level conflict,
    // stale Enrichment, and another User's listen must not count as Host coverage.
    let (b, album_b) = add_track(pool, "fallback", "Unknown Album", "Unknown Artist", None).await;
    let media_b = add_media(pool, b, "fallback.flac", 0).await;
    let stale_source_b = add_media(pool, b, "fallback.mp3", 1).await;
    prefer(pool, b, media_b).await;
    add_genre(pool, b, "unknown").await;
    observe(pool, media_b, 0, "recording", RECORDING_B, true, None).await;
    verify(pool, album_b, b, fixture.host_id, "conflict", "confirmed").await;
    enrich(pool, b, stale_source_b).await;
    full_listen(pool, fixture.member_id, b, "member-b").await;

    // Valid declarations still count when conflicting. Invalid examples and
    // ordered Artist conflicts remain visible; incomplete history is quarantined.
    let (c, album_c) = add_track(pool, "C", "Album C", "Artist C", Some("v1|c")).await;
    let media_c = add_media(pool, c, "c.flac", 1).await;
    let incomplete_c = add_media(pool, c, "c-old.mp3", 2).await;
    let other_current_c = add_media(pool, c, "c.ogg", 1).await;
    prefer(pool, c, media_c).await;
    add_genre(pool, c, "jazz").await;
    observe(pool, media_c, 0, "recording", RECORDING_C1, true, None).await;
    observe(pool, media_c, 1, "recording", RECORDING_C2, true, None).await;
    for order in 2..7 {
        observe(
            pool,
            media_c,
            order,
            "isrc",
            "bad",
            false,
            Some("malformed ISRC"),
        )
        .await;
    }
    observe(pool, media_c, 7, "artist", ARTIST_1, true, None).await;
    observe(pool, media_c, 8, "artist", ARTIST_2, true, None).await;
    observe(pool, other_current_c, 0, "artist", ARTIST_1, true, None).await;
    observe(pool, other_current_c, 1, "artist", ARTIST_3, true, None).await;
    observe(
        pool,
        incomplete_c,
        0,
        "recording",
        RECORDING_OLD,
        true,
        None,
    )
    .await;
    verify(pool, album_c, c, fixture.host_id, "rejected", "rejected").await;

    // A retained unavailable Track is excluded from every available-Track metric,
    // even when it has otherwise complete metadata and a Host Full Listen.
    let (unavailable, album_unavailable) =
        add_track(pool, "Unavailable", "Album U", "Artist U", Some("v1|u")).await;
    add_genre(pool, unavailable, "rock").await;
    verify(
        pool,
        album_unavailable,
        unavailable,
        fixture.host_id,
        "confirmed",
        "confirmed",
    )
    .await;
    full_listen(pool, fixture.host_id, unavailable, "host-unavailable").await;

    let report = load_report(pool, fixture.host_id, Issue::All, None)
        .await
        .unwrap();
    assert_eq!(report.available_tracks, 3);
    assert_eq!(report.unavailable_tracks, 1);
    for (key, covered, percentage) in [
        ("core", 2, "66.7%"),
        ("genres", 2, "66.7%"),
        ("identifiers", 2, "66.7%"),
        ("verification", 1, "33.3%"),
        ("enrichment", 1, "33.3%"),
        ("listens", 1, "33.3%"),
    ] {
        let metric = metric(&report, key);
        assert_eq!(metric.covered, covered, "{key}");
        assert_eq!(metric.total, 3, "{key}");
        assert_eq!(metric.percentage, percentage, "{key}");
    }
    assert_eq!(report.provenance.stale_enrichment, 1);
    assert_eq!(report.provenance.identifier_import_pending, 1);
    assert_eq!(report.provenance.identifier_import_incomplete, 1);
    assert_eq!(report.provenance.invalid_identifier_tracks, 1);
    assert_eq!(report.provenance.identifier_conflict_tracks, 1);
    assert_eq!(report.provenance.verification_rejected_tracks, 1);
    assert_eq!(report.provenance.verification_conflict_tracks, 1);

    assert_eq!(report.details.total_matching, 2);
    assert_eq!(report.details.rows.len(), 2);
    assert_eq!(report.details.rows[0].id, b);
    assert_eq!(report.details.rows[1].id, c);
    assert_eq!(report.details.rows[0].full_listen_count, 0);
    assert!(
        report.details.rows[0]
            .verification
            .contains("Album: conflict")
    );
    assert!(report.details.rows[0].enrichment.contains("Stale"));
    let c_notes = report.details.rows[1].metadata_notes.join("\n");
    assert!(c_notes.contains("5 invalid current identifier observation(s)"));
    assert_eq!(c_notes.matches("malformed ISRC").count(), 3);
    assert!(c_notes.contains("artist, recording"));
    assert!(!c_notes.contains("No valid current declared external identifier"));
    assert!(!report.details.rows.iter().any(|row| row.id == unavailable));

    for (issue, expected) in [
        (Issue::Core, 1),
        (Issue::Genres, 1),
        (Issue::Identifiers, 2),
        (Issue::Verification, 2),
        (Issue::Enrichment, 2),
        (Issue::Listens, 2),
        (Issue::Conflicts, 2),
    ] {
        let filtered = load_report(pool, fixture.host_id, issue, None)
            .await
            .unwrap();
        assert_eq!(filtered.details.total_matching, expected, "{issue:?}");
    }

    let summary = load_report_with_details(pool, fixture.host_id, Issue::All, None, false)
        .await
        .unwrap();
    assert!(!summary.details_requested);
    assert!(summary.details.rows.is_empty());
    assert_eq!(
        summary.details.total_matching,
        report.details.total_matching
    );
    assert_eq!(summary.review_issues.len(), 8);
    let summary_html = MetadataTemplate {
        host_name: "Host",
        htmx: false,
        report: summary,
    }
    .render()
    .unwrap();
    assert!(summary_html.contains("class=\"metadata-review-list\""));
    assert!(summary_html.contains(">Review</a>"));
    assert!(!summary_html.contains("<table"));
    assert!(!summary_html.contains("id=\"details\""));
    assert!(!summary_html.contains("Provenance and conflicts"));

    let html = MetadataTemplate {
        host_name: "Host",
        htmx: false,
        report,
    }
    .render()
    .unwrap();
    assert!(html.contains("Metadata Coverage"));
    assert!(html.contains("66.7%"));
    assert!(html.contains("filename/Unknown fallbacks"));
    assert!(html.contains("Conflicting current Track-level declarations"));
    assert!(html.contains(&format!("/tracks/{b}")));
    assert!(html.contains(&format!("/albums/{album_b}/musicbrainz")));
    assert!(html.contains("presence, not quality or recommendation eligibility"));
    assert!(!html.contains(">Unavailable</a>"));

    let response = page(
        Extension(pool.clone()),
        Query(MetadataQuery {
            issue: Some("core".to_string()),
            after: None,
        }),
        HeaderMap::new(),
    )
    .await
    .unwrap()
    .0;
    assert!(response.contains(&format!("data-track-id=\"{b}\"")));
    assert!(!response.contains(&format!("data-track-id=\"{c}\"")));

    let mut headers = HeaderMap::new();
    headers.insert("HX-Request", HeaderValue::from_static("true"));
    let fragment = page(
        Extension(pool.clone()),
        Query(MetadataQuery::default()),
        headers,
    )
    .await
    .unwrap()
    .0;
    assert!(!fragment.contains("<!doctype html>"));
    assert!(fragment.contains("id=\"content\""));
    assert!(fragment.contains("class=\"metadata-review-list\""));
    assert!(!fragment.contains("<table"));
    assert!(!fragment.contains("id=\"details\""));

    let error = page(
        Extension(pool.clone()),
        Query(MetadataQuery {
            issue: Some("not-a-view".to_string()),
            after: None,
        }),
        HeaderMap::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn empty_library_uses_not_applicable_percentages() {
    let fixture = Fixture::new().await;
    let report = load_report(&fixture.pool, fixture.host_id, Issue::All, None)
        .await
        .unwrap();
    assert_eq!(report.available_tracks, 0);
    assert_eq!(report.unavailable_tracks, 0);
    assert_eq!(report.details.total_matching, 0);
    assert!(report.details.rows.is_empty());
    assert!(report.metrics.iter().all(|metric| {
        metric.covered == 0 && metric.not_covered == 0 && metric.percentage == "—"
    }));
    let html = MetadataTemplate {
        host_name: "Host",
        htmx: true,
        report,
    }
    .render()
    .unwrap();
    assert!(html.contains("No playable Tracks"));
    assert!(html.contains("not applicable rather than 0% quality"));
}

#[tokio::test]
async fn detail_lists_are_explicitly_bounded_and_keyset_paginated() {
    let fixture = Fixture::new().await;
    let pool = &fixture.pool;
    let mut first_track = 0;
    for index in 0..30 {
        let title = format!("Track {index:02}");
        let key = format!("v1|bounded-{index}");
        let (track_id, _) = add_track(
            pool,
            &title,
            &format!("Album {index:02}"),
            "Bounded Artist",
            Some(&key),
        )
        .await;
        if index == 0 {
            first_track = track_id;
            for position in 1..8 {
                let extra_artist = artist(pool, &format!("Extra {position}")).await;
                sqlx::query(
                    "INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, ?)",
                )
                .bind(track_id)
                .bind(extra_artist)
                .bind(position)
                .execute(pool)
                .await
                .unwrap();
            }
        }
        let media_file_id = add_media(pool, track_id, &format!("{index:02}.flac"), 1).await;
        prefer(pool, track_id, media_file_id).await;
    }

    let first = load_report(pool, fixture.host_id, Issue::All, None)
        .await
        .unwrap();
    assert_eq!(first.details.total_matching, 30);
    assert_eq!(first.details.showing, 25);
    assert_eq!(first.details.rows.len(), 25);
    assert!(first.details.has_more);
    assert_eq!(first.details.rows[0].id, first_track);
    assert_eq!(first.details.rows[0].artist_credit_count, 8);
    assert_eq!(first.details.rows[0].artist_names.matches(',').count(), 5);
    let cursor = first.details.rows.last().unwrap().id;
    assert!(
        first
            .details
            .next_url
            .as_deref()
            .unwrap()
            .contains(&format!("after={cursor}"))
    );
    let html = MetadataTemplate {
        host_name: "Host",
        htmx: true,
        report: first,
    }
    .render()
    .unwrap();
    assert!(html.contains("Truncated:"));
    assert!(html.contains("Continue with the next 25"));
    assert!(html.contains("8 credits; first 6 shown"));

    let second = load_report(pool, fixture.host_id, Issue::All, Some(cursor))
        .await
        .unwrap();
    assert_eq!(second.details.total_matching, 30);
    assert_eq!(second.details.showing, 5);
    assert_eq!(second.details.rows.len(), 5);
    assert!(!second.details.has_more);
    assert!(second.details.next_url.is_none());
    assert!(second.details.rows.iter().all(|row| row.id > cursor));
}
