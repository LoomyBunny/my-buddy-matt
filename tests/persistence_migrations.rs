use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use sqlx::{Row, SqlitePool};
use tempfile::tempdir;

#[derive(Debug, PartialEq)]
struct Snapshot {
    schema: Vec<Vec<String>>,
    tables: BTreeMap<String, Vec<Vec<String>>>,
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
    assert_healthy(&pool).await;
    let before = snapshot(&pool).await;
    assert_eq!(
        migration_versions(&pool).await,
        (1..=16).collect::<Vec<_>>()
    );
    assert_eq!(
        before.tables.len(),
        32,
        "all app tables plus the SQLx ledger"
    );

    migrator.run(&pool).await.unwrap();
    assert_eq!(
        snapshot(&pool).await,
        before,
        "re-run changed persistent rows"
    );
    pool.close().await;

    let reopened = connect(&temporary.path().join("app.db")).await;
    migrator.run(&reopened).await.unwrap();
    assert_eq!(
        snapshot(&reopened).await,
        before,
        "close/reopen/re-run changed persistent rows"
    );
    assert_healthy(&reopened).await;
}

#[tokio::test]
async fn upgrade_0015_to_0016_preserves_all_existing_rows_then_is_idempotent() {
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
    assert_eq!(
        migration_versions(&pool).await,
        (1..=16).collect::<Vec<_>>()
    );
    let upgraded = snapshot(&pool).await;
    for (table, rows) in &before.tables {
        if table == "_sqlx_migrations" {
            continue;
        }
        assert_eq!(
            upgraded.tables.get(table),
            Some(rows),
            "0015 -> 0016 changed existing table {table}"
        );
    }
    assert_eq!(upgraded.tables["recommendation_feedback"].len(), 0);
    assert_healthy(&pool).await;

    sqlx::raw_sql(include_str!("fixtures/persistence_feedback.sql"))
        .execute(&pool)
        .await
        .unwrap();
    let populated = snapshot(&pool).await;
    migrator.run(&pool).await.unwrap();
    assert_eq!(
        snapshot(&pool).await,
        populated,
        "idempotent re-run changed the new feedback state"
    );
}
