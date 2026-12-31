use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use sqlx::{Row, SqlitePool};
use tempfile::tempdir;

/// Reviewed migration ledger. Version 18 is deliberately absent: that number
/// is reserved for the enrichment-queue workstream (HANDOFF.md workstream H).
/// 0019 is the reviewed anchor-aware Up Next migration (#31), 0020 adds the
/// optional mean embedding (#34), and 0021 adds MusicExtractor summaries (#35).
const EXPECTED_MIGRATION_VERSIONS: &[i64] = &[
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 19, 20, 21,
];
const CURRENT_APPLICATION_TABLES: &[&str] = &[
    "albums",
    "artists",
    "media_file_genres",
    "media_file_identifier_observations",
    "media_files",
    "metadata_corrections",
    "mix_tracks",
    "mixes",
    "musicbrainz_album_raw_responses",
    "musicbrainz_album_verifications",
    "musicbrainz_provider_retry_state",
    "musicbrainz_raw_responses",
    "musicbrainz_release_candidates",
    "musicbrainz_track_verifications",
    "musicbrainz_verification_runs",
    "playback_sessions",
    "recommendation_feedback",
    "scan_errors",
    "scan_status",
    "track_artists",
    "track_enrichment",
    "track_full_listens",
    "track_genres",
    "tracks",
    "up_next_base_order",
    "up_next_base_scores",
    "up_next_candidates",
    "up_next_genre_order",
    "up_next_genre_profile",
    "up_next_genre_state",
    "up_next_lists",
    "up_next_runs",
    "up_next_state",
    "up_next_track_genres",
    "users",
];
const POST_0015_TABLES: &[&str] = &[
    "metadata_corrections",
    "recommendation_feedback",
    "up_next_genre_order",
    "up_next_genre_state",
    "up_next_track_genres",
];
const POST_0015_SCHEMA_KEYS: &[(&str, &str, &str)] = &[
    (
        "index",
        "metadata_corrections_current",
        "metadata_corrections",
    ),
    (
        "index",
        "metadata_corrections_track_history",
        "metadata_corrections",
    ),
    (
        "index",
        "metadata_corrections_user_field",
        "metadata_corrections",
    ),
    (
        "index",
        "recommendation_feedback_user_artist",
        "recommendation_feedback",
    ),
    (
        "index",
        "recommendation_feedback_user_signal",
        "recommendation_feedback",
    ),
    (
        "index",
        "recommendation_feedback_user_track",
        "recommendation_feedback",
    ),
    (
        "index",
        "up_next_track_genres_value",
        "up_next_track_genres",
    ),
    ("table", "metadata_corrections", "metadata_corrections"),
    (
        "table",
        "recommendation_feedback",
        "recommendation_feedback",
    ),
    ("table", "up_next_genre_order", "up_next_genre_order"),
    ("table", "up_next_genre_state", "up_next_genre_state"),
    ("table", "up_next_track_genres", "up_next_track_genres"),
];

#[derive(Debug, PartialEq)]
struct Snapshot {
    schema: Vec<Vec<String>>,
    tables: BTreeMap<String, Vec<Vec<String>>>,
}

fn schema_sql(row: &[String]) -> String {
    let quoted = &row[3];
    let inner = quoted
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .unwrap_or(quoted);
    inner
        .replace("''", "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("( ", "(")
        .replace(" )", ")")
}

fn assert_schema_fragment(
    snapshot: &Snapshot,
    kind: &str,
    name: &str,
    table: &str,
    fragment: &str,
) {
    let row = snapshot
        .schema
        .iter()
        .find(|row| row[0] == kind && row[1] == name)
        .unwrap_or_else(|| panic!("missing {kind} {name} in current schema"));
    assert_eq!(row[2], table, "wrong parent table for {kind} {name}");
    let actual = schema_sql(row);
    let expected = fragment
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("( ", "(")
        .replace(" )", ")");
    assert!(
        actual.contains(&expected),
        "{kind} {name} lacks reviewed SQL fragment {expected:?}: {actual}"
    );
}

fn assert_current_schema_sql(snapshot: &Snapshot) {
    for fragment in [
        "track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE",
        "user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE RESTRICT",
        "field TEXT NOT NULL CHECK (field IN ('title', 'artist_names', 'album_title', 'genre', 'identifier', 'enrichment_note'))",
        "operation TEXT NOT NULL CHECK (operation IN ('set', 'clear'))",
        "raw_value TEXT NOT NULL CHECK (length(raw_value) <= 4096)",
        "normalized_value TEXT NOT NULL CHECK (length(normalized_value) <= 4096)",
        "display_value TEXT NOT NULL CHECK (length(display_value) <= 4096)",
        "idempotency_key TEXT NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 128)",
        "supersedes_id INTEGER REFERENCES metadata_corrections(id) ON DELETE SET NULL",
        "UNIQUE (user_id, idempotency_key)",
    ] {
        assert_schema_fragment(
            snapshot,
            "table",
            "metadata_corrections",
            "metadata_corrections",
            fragment,
        );
    }
    for (name, fragment) in [
        (
            "metadata_corrections_current",
            "ON metadata_corrections (user_id, track_id, field, value_key, id DESC)",
        ),
        (
            "metadata_corrections_track_history",
            "ON metadata_corrections (track_id, id DESC)",
        ),
        (
            "metadata_corrections_user_field",
            "ON metadata_corrections (user_id, field, track_id, value_key)",
        ),
    ] {
        assert_schema_fragment(snapshot, "index", name, "metadata_corrections", fragment);
    }
    for (name, fragment) in [
        (
            "recommendation_feedback_user_artist",
            "ON recommendation_feedback (user_id, artist_id) WHERE artist_id IS NOT NULL",
        ),
        (
            "recommendation_feedback_user_track",
            "ON recommendation_feedback (user_id, track_id) WHERE track_id IS NOT NULL",
        ),
    ] {
        assert_schema_fragment(snapshot, "index", name, "recommendation_feedback", fragment);
    }
    assert_schema_fragment(
        snapshot,
        "table",
        "track_enrichment",
        "track_enrichment",
        "mean_embedding BLOB CHECK (mean_embedding IS NULL OR length(mean_embedding) = 5120)",
    );
    assert_schema_fragment(
        snapshot,
        "table",
        "track_enrichment",
        "track_enrichment",
        "music_extractor_summary_json TEXT CHECK (music_extractor_summary_json IS NULL OR (json_valid(music_extractor_summary_json) AND length(CAST(music_extractor_summary_json AS BLOB)) <= 204800))",
    );
    // Reviewed anchor-aware Up Next objects (#31, migration 0019).
    for (name, fragment) in [
        (
            "up_next_track_genres",
            "PRIMARY KEY (run_id, track_id, normalized_value)",
        ),
        (
            "up_next_genre_order",
            "UNIQUE (run_id, normalized_value, track_id)",
        ),
        (
            "up_next_genre_state",
            "ready INTEGER NOT NULL CHECK (ready IN (0, 1))",
        ),
    ] {
        assert_schema_fragment(snapshot, "table", name, name, fragment);
    }
    assert_schema_fragment(
        snapshot,
        "index",
        "up_next_track_genres_value",
        "up_next_track_genres",
        "ON up_next_track_genres (run_id, normalized_value, track_id)",
    );
}

fn quote_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

async fn connect(path: &Path) -> SqlitePool {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true);
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap()
}

fn string_row(row: &sqlx::sqlite::SqliteRow, width: usize) -> Vec<String> {
    (0..width)
        .map(|index| row.try_get::<String, _>(index).unwrap())
        .collect()
}

/// Snapshot values through SQLite's typeof/quote functions rather than decoding
/// into Rust structs. This covers every current and future column, including
/// blobs, nulls, real numbers, and cached provider response bodies.
async fn snapshot(pool: &SqlitePool) -> Snapshot {
    let schema_rows = sqlx::query(
        "SELECT type, name, tbl_name, quote(sql) FROM sqlite_master \
         WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name, tbl_name",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let schema = schema_rows.iter().map(|row| string_row(row, 4)).collect();

    let table_rows = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type='table' \
         AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let mut tables = BTreeMap::new();
    for table_row in table_rows {
        let table: String = table_row.try_get(0).unwrap();
        let quoted_table = quote_identifier(&table);
        let column_rows = sqlx::query(&format!("PRAGMA table_info({quoted_table})"))
            .fetch_all(pool)
            .await
            .unwrap();
        let mut columns = Vec::new();
        let mut primary_key = Vec::new();
        for column in column_rows {
            let name: String = column.try_get("name").unwrap();
            let position: i64 = column.try_get("pk").unwrap();
            columns.push(name.clone());
            if position > 0 {
                primary_key.push((position, name));
            }
        }
        primary_key.sort_by_key(|(position, _)| *position);
        let selected = columns
            .iter()
            .flat_map(|name| {
                let quoted = quote_identifier(name);
                [format!("typeof({quoted})"), format!("quote({quoted})")]
            })
            .collect::<Vec<_>>()
            .join(", ");
        let order = if primary_key.is_empty() {
            "rowid".to_string()
        } else {
            primary_key
                .iter()
                .map(|(_, name)| quote_identifier(name))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let rows = sqlx::query(&format!(
            "SELECT {selected} FROM {quoted_table} ORDER BY {order}"
        ))
        .fetch_all(pool)
        .await
        .unwrap();
        let values = rows
            .iter()
            .map(|row| string_row(row, columns.len() * 2))
            .collect();
        tables.insert(table, values);
    }
    Snapshot { schema, tables }
}

async fn assert_healthy(pool: &SqlitePool) {
    let integrity = sqlx::query_scalar::<_, String>("PRAGMA integrity_check")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(integrity, "ok");
    let foreign_keys =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM pragma_foreign_key_check")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(foreign_keys, 0);
}

async fn migration_versions(pool: &SqlitePool) -> Vec<i64> {
    sqlx::query_scalar::<_, i64>("SELECT version FROM _sqlx_migrations ORDER BY version")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn assert_current_schema(pool: &SqlitePool, snapshot: &Snapshot) {
    assert_eq!(
        migration_versions(pool).await.as_slice(),
        EXPECTED_MIGRATION_VERSIONS,
        "an unreviewed migration changed the current schema expectation"
    );
    let actual_tables = snapshot
        .tables
        .keys()
        .filter(|table| table.as_str() != "_sqlx_migrations")
        .cloned()
        .collect::<Vec<_>>();
    let expected_tables = CURRENT_APPLICATION_TABLES
        .iter()
        .map(|table| table.to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        actual_tables, expected_tables,
        "an unreviewed application table changed the current schema expectation"
    );
    assert_eq!(snapshot.tables.len(), CURRENT_APPLICATION_TABLES.len() + 1);
    assert_current_schema_sql(snapshot);
}

async fn assert_populated_corrections(pool: &SqlitePool) {
    let rows = sqlx::query_as::<_, (i64, i64)>(
        "SELECT user_id, COUNT(*) FROM metadata_corrections GROUP BY user_id ORDER BY user_id",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![(1, 1), (2, 1)],
        "expected two per-User corrections"
    );
}

fn write_migrations_through_0015(directory: &Path) {
    fs::create_dir_all(directory).unwrap();
    for (filename, sql) in [
        ("0001_init.sql", include_str!("../migrations/0001_init.sql")),
        (
            "0002_library.sql",
            include_str!("../migrations/0002_library.sql"),
        ),
        (
            "0003_scan_lifecycle.sql",
            include_str!("../migrations/0003_scan_lifecycle.sql"),
        ),
        (
            "0004_play_events.sql",
            include_str!("../migrations/0004_play_events.sql"),
        ),
        (
            "0005_logical_tracks.sql",
            include_str!("../migrations/0005_logical_tracks.sql"),
        ),
        (
            "0006_mixes_enrichment.sql",
            include_str!("../migrations/0006_mixes_enrichment.sql"),
        ),
        (
            "0007_playback_sessions.sql",
            include_str!("../migrations/0007_playback_sessions.sql"),
        ),
        (
            "0008_musicbrainz_pilot.sql",
            include_str!("../migrations/0008_musicbrainz_pilot.sql"),
        ),
        (
            "0009_provider_retry_state.sql",
            include_str!("../migrations/0009_provider_retry_state.sql"),
        ),
        (
            "0010_prepared_up_next.sql",
            include_str!("../migrations/0010_prepared_up_next.sql"),
        ),
        (
            "0011_up_next_bounded_scoring.sql",
            include_str!("../migrations/0011_up_next_bounded_scoring.sql"),
        ),
        (
            "0012_up_next_base_order.sql",
            include_str!("../migrations/0012_up_next_base_order.sql"),
        ),
        (
            "0013_up_next_worker_fencing.sql",
            include_str!("../migrations/0013_up_next_worker_fencing.sql"),
        ),
        (
            "0014_up_next_scan_fencing.sql",
            include_str!("../migrations/0014_up_next_scan_fencing.sql"),
        ),
        (
            "0015_up_next_resumable_base_order.sql",
            include_str!("../migrations/0015_up_next_resumable_base_order.sql"),
        ),
    ] {
        fs::write(directory.join(filename), sql).unwrap();
    }
}

#[tokio::test]
async fn current_migrations_are_idempotent_and_preserve_every_application_row() {
    let temporary = tempdir().unwrap();
    let pool = connect(&temporary.path().join("app.db")).await;
    let migrator = sqlx::migrate!("./migrations");
    migrator.run(&pool).await.unwrap();
    sqlx::raw_sql(include_str!("fixtures/persistence_state.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("fixtures/persistence_feedback.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("fixtures/persistence_corrections.sql"))
        .execute(&pool)
        .await
        .unwrap();
    assert_healthy(&pool).await;
    assert_populated_corrections(&pool).await;
    let before = snapshot(&pool).await;
    assert_current_schema(&pool, &before).await;

    migrator.run(&pool).await.unwrap();
    assert_eq!(
        snapshot(&pool).await,
        before,
        "re-run changed persistent rows"
    );
    pool.close().await;

    let reopened = connect(&temporary.path().join("app.db")).await;
    migrator.run(&reopened).await.unwrap();
    let reopened_snapshot = snapshot(&reopened).await;
    assert_eq!(
        reopened_snapshot, before,
        "close/reopen/re-run changed persistent rows"
    );
    assert_current_schema(&reopened, &reopened_snapshot).await;
    assert_populated_corrections(&reopened).await;
    assert_healthy(&reopened).await;
}

#[tokio::test]
async fn upgrade_0015_to_current_preserves_all_existing_rows_then_is_idempotent() {
    let temporary = tempdir().unwrap();
    let pool = connect(&temporary.path().join("app.db")).await;
    let old_migrations = temporary.path().join("migrations-0015");
    write_migrations_through_0015(&old_migrations);
    sqlx::migrate::Migrator::new(old_migrations.as_path())
        .await
        .unwrap()
        .run(&pool)
        .await
        .unwrap();
    assert_eq!(
        migration_versions(&pool).await,
        (1..=15).collect::<Vec<_>>()
    );
    sqlx::raw_sql(include_str!("fixtures/persistence_state.sql"))
        .execute(&pool)
        .await
        .unwrap();
    assert_healthy(&pool).await;
    let before = snapshot(&pool).await;

    let migrator = sqlx::migrate!("./migrations");
    migrator.run(&pool).await.unwrap();
    let upgraded = snapshot(&pool).await;
    assert_current_schema(&pool, &upgraded).await;
    let schema_key = |row: &Vec<String>| (row[0].clone(), row[1].clone(), row[2].clone());
    let before_schema = before
        .schema
        .iter()
        .map(|row| (schema_key(row), row))
        .collect::<BTreeMap<_, _>>();
    let upgraded_schema = upgraded
        .schema
        .iter()
        .map(|row| (schema_key(row), row))
        .collect::<BTreeMap<_, _>>();
    for (key, row) in &before_schema {
        let upgraded_row = upgraded_schema.get(key).copied().unwrap_or_else(|| {
            panic!("existing schema object disappeared during upgrade: {key:?}")
        });
        if key.1 == "track_enrichment" && key.0 == "table" {
            // Migrations 0020/0021 are the sole reviewed changes to an existing
            // table: nullable columns appended without altering older columns.
            let old_sql = schema_sql(row);
            // SQLite formats ADD COLUMN with a newline before the comma;
            // normalize that formatting only for this reviewed comparison.
            let upgraded_sql = schema_sql(upgraded_row).replace(" ,", ",");
            assert_eq!(upgraded_sql.matches("mean_embedding BLOB").count(), 1);
            assert_eq!(
                upgraded_sql
                    .matches("music_extractor_summary_json TEXT")
                    .count(),
                1
            );
            let without_mean = upgraded_sql.replace(
                ", mean_embedding BLOB CHECK (mean_embedding IS NULL OR length(mean_embedding) = 5120)",
                "",
            );
            let without_reviewed_additions = without_mean.replace(
                ", music_extractor_summary_json TEXT CHECK (music_extractor_summary_json IS NULL OR (json_valid(music_extractor_summary_json) AND length(CAST(music_extractor_summary_json AS BLOB)) <= 204800))",
                "",
            );
            assert_eq!(
                without_reviewed_additions, old_sql,
                "migrations 0020/0021 changed more than their reviewed nullable columns"
            );
        } else {
            assert_eq!(
                Some(upgraded_row),
                Some(*row),
                "existing schema SQL changed for {key:?}"
            );
        }
    }
    let new_schema_keys = upgraded_schema
        .keys()
        .filter(|key| !before_schema.contains_key(*key))
        .cloned()
        .collect::<Vec<_>>();
    let expected_schema_keys = POST_0015_SCHEMA_KEYS
        .iter()
        .map(|(kind, name, table)| (kind.to_string(), name.to_string(), table.to_string()))
        .collect::<Vec<_>>();
    assert_eq!(
        new_schema_keys, expected_schema_keys,
        "unreviewed schema objects appeared or reviewed objects are missing"
    );
    for (table, rows) in &before.tables {
        if table == "_sqlx_migrations" {
            continue;
        }
        let upgraded_rows = upgraded
            .tables
            .get(table)
            .unwrap_or_else(|| panic!("existing table disappeared during upgrade: {table}"));
        if table == "track_enrichment" {
            assert_eq!(upgraded_rows.len(), rows.len());
            for (old_row, upgraded_row) in rows.iter().zip(upgraded_rows) {
                assert_eq!(
                    &upgraded_row[..old_row.len()],
                    old_row.as_slice(),
                    "migrations 0020/0021 changed a pre-existing track_enrichment value"
                );
                assert_eq!(
                    &upgraded_row[old_row.len()..],
                    &[
                        "null".to_string(),
                        "NULL".to_string(),
                        "null".to_string(),
                        "NULL".to_string()
                    ],
                    "existing enrichment must gain NULL mean_embedding and summary values"
                );
            }
        } else {
            assert_eq!(
                Some(upgraded_rows),
                Some(rows),
                "0015 -> current changed existing table {table}"
            );
        }
    }
    let new_tables = upgraded
        .tables
        .keys()
        .filter(|table| !before.tables.contains_key(*table))
        .cloned()
        .collect::<Vec<_>>();
    let expected_new_tables = POST_0015_TABLES
        .iter()
        .map(|table| table.to_string())
        .collect::<Vec<_>>();
    assert_eq!(new_tables, expected_new_tables);
    for table in POST_0015_TABLES {
        assert_eq!(upgraded.tables[*table].len(), 0);
    }
    let before_ledger = &before.tables["_sqlx_migrations"];
    let upgraded_ledger = &upgraded.tables["_sqlx_migrations"];
    // 0016, 0017, 0019, 0020, and 0021 follow the 0015 baseline; 0018 remains reserved.
    assert_eq!(upgraded_ledger.len(), before_ledger.len() + 5);
    assert_eq!(
        &upgraded_ledger[..before_ledger.len()],
        before_ledger.as_slice(),
        "existing SQLx ledger rows changed during upgrade"
    );
    assert_healthy(&pool).await;

    sqlx::raw_sql(include_str!("fixtures/persistence_feedback.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("fixtures/persistence_corrections.sql"))
        .execute(&pool)
        .await
        .unwrap();
    assert_populated_corrections(&pool).await;
    let populated = snapshot(&pool).await;
    migrator.run(&pool).await.unwrap();
    assert_eq!(
        snapshot(&pool).await,
        populated,
        "idempotent re-run changed current feedback/correction state"
    );
    assert_current_schema(&pool, &populated).await;
}

#[tokio::test]
#[should_panic(expected = "missing index metadata_corrections_current")]
async fn current_schema_expectations_reject_a_missing_correction_index() {
    let temporary = tempdir().unwrap();
    let pool = connect(&temporary.path().join("app.db")).await;
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("DROP INDEX metadata_corrections_current")
        .execute(&pool)
        .await
        .unwrap();
    let snapshot = snapshot(&pool).await;
    assert_current_schema(&pool, &snapshot).await;
}

#[tokio::test]
async fn migration_0021_enforces_summary_json_and_size_and_preserves_legacy_null() {
    let temporary = tempdir().unwrap();
    let pool = connect(&temporary.path().join("app.db")).await;
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::raw_sql(
        r#"
        INSERT INTO artists (id, name) VALUES (1, 'Summary Artist');
        INSERT INTO albums (id, title, album_artist_id)
        VALUES (1, 'Summary Album', 1);
        INSERT INTO tracks (
            id, title, album_id, duration_ms, normalized_identity_key
        ) VALUES (1, 'Summary Track', 1, 1000, 'summary-track');
        INSERT INTO track_enrichment (
            track_id, analyzer_name, analyzer_version, source_sha256
        ) VALUES (1, 'essentia', 'legacy', 'abc123');
        "#,
    )
    .execute(&pool)
    .await
    .unwrap();

    let legacy = sqlx::query_scalar::<_, Option<String>>(
        "SELECT music_extractor_summary_json FROM track_enrichment WHERE track_id = 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(legacy, None);

    let valid = r#"{"lowlevel":{"mfcc":{"mean":[0.25]},"spectral_centroid":{"mean":1400.0}},"tonal":{"hpcp":{"mean":[0.1]}},"rhythm":{"bpm":120.0,"danceability":0.75}}"#;
    sqlx::query("UPDATE track_enrichment SET music_extractor_summary_json = ? WHERE track_id = 1")
        .bind(valid)
        .execute(&pool)
        .await
        .unwrap();
    let stored = sqlx::query_scalar::<_, String>(
        "SELECT music_extractor_summary_json FROM track_enrichment WHERE track_id = 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, valid);
    let bpm = sqlx::query_scalar::<_, f64>(
        "SELECT json_extract(music_extractor_summary_json, '$.rhythm.bpm') \
         FROM track_enrichment WHERE track_id = 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(bpm, 120.0);

    for invalid in [
        "not-json".to_string(),
        format!("\"{}\"", "x".repeat(204800)),
    ] {
        let error = sqlx::query(
            "UPDATE track_enrichment SET music_extractor_summary_json = ? WHERE track_id = 1",
        )
        .bind(invalid)
        .execute(&pool)
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("CHECK constraint failed"),
            "unexpected constraint error: {error}"
        );
    }
}
