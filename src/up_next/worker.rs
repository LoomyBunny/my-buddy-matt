use std::collections::HashMap;
use std::fmt::{Display, Formatter};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, NaiveDate, Utc};
use sqlx::{QueryBuilder, Sqlite, SqlitePool, Transaction};

use super::provenance::library_generation;
use super::{
    RANKER_VERSION, RUN_COLUMNS, RunInput, RunRow, UpNextOptions, fingerprint, load_run,
    load_state, load_state_tx, weights_fingerprint,
};
use crate::db::HOST_ROLE;
use crate::feedback::{self, ELIGIBLE_TRACK_SQL, MAX_RANKING_INPUT_ATTEMPTS};
use crate::metadata_coverage::corrections::{self, CORRECTED_METADATA_POLICY_VERSION};
use crate::mixes::{self, LocalBaseProfile, MixWeights};

#[derive(Debug)]
struct Superseded;

impl Display for Superseded {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Up Next run was superseded")
    }
}

impl std::error::Error for Superseded {}

pub async fn mark_scan_started(pool: &SqlitePool, worker_token: &str) -> Result<()> {
    let mut tx = crate::db::begin_immediate(pool).await?;
    mark_scan_started_tx(&mut tx, worker_token).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn mark_scan_started_tx(
    tx: &mut Transaction<'_, Sqlite>,
    worker_token: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE up_next_state SET scan_state = 'scanning', scan_token = ?, \
         failure_message = NULL WHERE id = 1",
    )
    .bind(worker_token)
    .execute(&mut **tx)
    .await
    .context("failed to mark Up Next data as scanning")?;
    Ok(())
}

pub async fn mark_scan_failed(pool: &SqlitePool, worker_token: &str, message: &str) -> Result<()> {
    let mut tx = crate::db::begin_immediate(pool).await?;
    sqlx::query(
        "UPDATE up_next_runs SET status = 'failed', failure_message = ?, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
         WHERE id = (SELECT current_run_id FROM up_next_state WHERE id = 1) \
           AND status = 'processing' AND worker_token = ? \
           AND (SELECT scan_token FROM up_next_state WHERE id = 1) = ?",
    )
    .bind(message)
    .bind(worker_token)
    .bind(worker_token)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE up_next_state SET scan_state = 'failed', failure_message = ? \
         WHERE id = 1 AND scan_token = ?",
    )
    .bind(message)
    .bind(worker_token)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn run_is_processable(
    tx: &mut Transaction<'_, Sqlite>,
    run: &RunRow,
    worker_token: &str,
) -> Result<bool> {
    let state = load_state_tx(tx).await?;
    let (status, current_worker_token) = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT status, worker_token FROM up_next_runs WHERE id = ?",
    )
    .bind(run.id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(state.current_run_id == Some(run.id)
        && state.scan_state == "idle"
        && state.scan_token.as_deref() == Some(worker_token)
        && state.input_revision == run.input_revision
        && status == "processing"
        && current_worker_token.as_deref() == Some(worker_token))
}

async fn prepare_run(
    pool: &SqlitePool,
    input: &RunInput<'_>,
    options: &UpNextOptions,
) -> Result<(i64, bool)> {
    let mut tx = crate::db::begin_immediate(pool).await?;
    let state = load_state_tx(&mut tx).await?;
    if state.scan_state != "scanning"
        || state.scan_token.as_deref() != Some(input.worker_token)
        || state.input_revision != input.input_revision
    {
        tx.rollback().await?;
        return Err(anyhow!(Superseded));
    }
    // Revision is global, but feedback invalidation is owner-scoped. Recheck
    // the owner's actual profile inside this immediate transaction so a
    // different User's skipped revision cannot validate stale work.
    let current_profile = feedback::load_profile_tx(&mut tx, input.user_id)
        .await
        .map_err(|error| anyhow!(error.to_string()))?;
    if current_profile.fingerprint() != input.feedback_fingerprint {
        tx.rollback().await?;
        return Err(anyhow!(Superseded));
    }
    let select = format!(
        "SELECT {RUN_COLUMNS} FROM up_next_runs \
         WHERE user_id = ? AND scanner_generation = ? AND ranker_version = ? \
           AND input_fingerprint = ? AND input_revision = ? AND candidate_limit = ?"
    );
    let existing = sqlx::query_as::<_, RunRow>(&select)
        .bind(input.user_id)
        .bind(input.scanner_generation)
        .bind(RANKER_VERSION)
        .bind(input.input_fingerprint)
        .bind(input.input_revision)
        .bind(options.candidate_limit as i64)
        .fetch_optional(&mut *tx)
        .await?;

    let (run_id, already_completed) = if let Some(run) = existing {
        let owned_lists =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM up_next_lists WHERE run_id = ?")
                .bind(run.id)
                .fetch_one(&mut *tx)
                .await?;
        // Only one current list exists per Track. If another run has overwritten
        // any processed prefix rows, an old cursor no longer describes the work
        // that remains. An intervening run with no anchor writes does not invalidate
        // the prefix, so compare actual ownership rather than resetting on run switch.
        let replay_anchors = if run.status == "completed" {
            owned_lists != run.total_tracks
        } else {
            let owned_prefix = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM up_next_lists \
                 WHERE run_id = ? AND track_id <= ?",
            )
            .bind(run.id)
            .bind(run.last_track_id)
            .fetch_one(&mut *tx)
            .await?;
            owned_prefix != run.completed_tracks
        };
        if run.status == "completed" && !replay_anchors {
            sqlx::query("UPDATE up_next_runs SET reused_tracks = total_tracks WHERE id = ?")
                .bind(run.id)
                .execute(&mut *tx)
                .await?;
            (run.id, true)
        } else {
            sqlx::query(
                "UPDATE up_next_runs SET status = 'processing', batch_size = ?, \
                 worker_token = ?, failure_message = NULL, finished_at = NULL, \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
            )
            .bind(options.batch_size as i64)
            .bind(input.worker_token)
            .bind(run.id)
            .execute(&mut *tx)
            .await?;
            if replay_anchors {
                sqlx::query(
                    "UPDATE up_next_runs SET completed_tracks = 0, reused_tracks = 0, \
                     last_track_id = 0 WHERE id = ?",
                )
                .bind(run.id)
                .execute(&mut *tx)
                .await?;
            }
            (run.id, false)
        }
    } else {
        let total_tracks = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM tracks")
            .fetch_one(&mut *tx)
            .await?;
        let run_id = sqlx::query(
            "INSERT INTO up_next_runs (\
                user_id, scanner_generation, ranker_version, input_fingerprint, \
                input_revision, ranking_date, weights_fingerprint, candidate_limit, \
                batch_size, worker_token, status, total_tracks\
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'processing', ?)",
        )
        .bind(input.user_id)
        .bind(input.scanner_generation)
        .bind(RANKER_VERSION)
        .bind(input.input_fingerprint)
        .bind(input.input_revision)
        .bind(input.ranking_date)
        .bind(input.weights_hash)
        .bind(options.candidate_limit as i64)
        .bind(options.batch_size as i64)
        .bind(input.worker_token)
        .bind(total_tracks)
        .execute(&mut *tx)
        .await?
        .last_insert_rowid();
        (run_id, false)
    };

    sqlx::query(
        "UPDATE up_next_state SET current_run_id = ?, scan_state = 'idle', \
         scan_token = ?, failure_message = NULL WHERE id = 1",
    )
    .bind(run_id)
    .bind(input.worker_token)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((run_id, already_completed))
}

async fn ensure_genre_profile(
    pool: &SqlitePool,
    run: &RunRow,
    worker_token: &str,
) -> Result<LocalBaseProfile> {
    let stored = sqlx::query_as::<_, (String, f64)>(
        "SELECT normalized_value, weight FROM up_next_genre_profile \
         WHERE run_id = ? ORDER BY normalized_value",
    )
    .bind(run.id)
    .fetch_all(pool)
    .await?;
    if !stored.is_empty() {
        return Ok(LocalBaseProfile {
            weights: stored.into_iter().collect::<HashMap<_, _>>(),
        });
    }

    let profile = mixes::load_local_base_profile(pool, run.user_id)
        .await
        .map_err(|error| anyhow!(error.to_string()))?;
    let mut tx = crate::db::begin_immediate(pool).await?;
    if !run_is_processable(&mut tx, run, worker_token).await? {
        tx.rollback().await?;
        return Err(anyhow!(Superseded));
    }
    for (genre, weight) in &profile.weights {
        sqlx::query(
            "INSERT INTO up_next_genre_profile (run_id, normalized_value, weight) \
             VALUES (?, ?, ?) ON CONFLICT(run_id, normalized_value) DO NOTHING",
        )
        .bind(run.id)
        .bind(genre)
        .bind(weight)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(profile)
}

fn ranking_time(run: &RunRow) -> Result<DateTime<Utc>> {
    NaiveDate::parse_from_str(&run.ranking_date, "%Y-%m-%d")
        .map(|date| {
            date.and_hms_opt(0, 0, 0)
                .expect("midnight is a valid time")
                .and_utc()
        })
        .with_context(|| format!("invalid Up Next ranking date {}", run.ranking_date))
}

async fn score_batches(
    pool: &SqlitePool,
    run_id: i64,
    weights: &MixWeights,
    options: &UpNextOptions,
    worker_token: &str,
) -> Result<()> {
    let run = load_run(pool, run_id)
        .await?
        .ok_or_else(|| anyhow!("Up Next run {run_id} disappeared"))?;
    let playable_total = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM tracks t \
         JOIN media_files preferred \
           ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id",
    )
    .fetch_one(pool)
    .await?;
    if run.scored_tracks >= playable_total {
        return Ok(());
    }

    let profile = ensure_genre_profile(pool, &run, worker_token).await?;
    let feedback = feedback::load_profile(pool, run.user_id)
        .await
        .map_err(|error| anyhow!(error.to_string()))?;
    let now = ranking_time(&run)?;
    let mut gate_index = 0usize;
    loop {
        let run = load_run(pool, run_id)
            .await?
            .ok_or_else(|| anyhow!("Up Next run {run_id} disappeared"))?;
        if run.scored_tracks >= playable_total {
            break;
        }
        let mut batch = mixes::load_local_base_batch(
            pool,
            run.user_id,
            run.score_cursor,
            options.batch_size,
            now,
        )
        .await
        .map_err(|error| anyhow!(error.to_string()))?;
        if batch.is_empty() {
            break;
        }
        mixes::score_local_base_batch(&mut batch, &profile, weights, now, &feedback);
        let last_track_id = batch.last().expect("nonempty batch").id;

        let mut tx = crate::db::begin_immediate(pool).await?;
        if !run_is_processable(&mut tx, &run, worker_token).await? {
            tx.rollback().await?;
            return Err(anyhow!(Superseded));
        }
        let mut insert = QueryBuilder::<Sqlite>::new(
            "INSERT INTO up_next_base_scores (run_id, track_id, base_score) ",
        );
        insert.push_values(batch.iter(), |mut values, track| {
            values
                .push_bind(run_id)
                .push_bind(track.id)
                .push_bind(track.base_score);
        });
        insert.build().execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE up_next_runs SET \
                scored_tracks = scored_tracks + ?, score_cursor = ?, \
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                WHERE id = ? AND worker_token = ?",
        )
        .bind(batch.len() as i64)
        .bind(last_track_id)
        .bind(run_id)
        .bind(worker_token)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        wait_for_test_gate(options, gate_index, "scoring-", worker_token).await?;
        gate_index += 1;
        if !options.batch_delay.is_zero() {
            tokio::time::sleep(options.batch_delay).await;
        }
    }

    let stored_scores =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM up_next_base_scores WHERE run_id = ?")
            .bind(run_id)
            .fetch_one(pool)
            .await?;
    if stored_scores != playable_total {
        anyhow::bail!(
            "Up Next scoring ended with {stored_scores} of {playable_total} playable Tracks"
        );
    }
    Ok(())
}

async fn load_base_order_batch(
    pool: &SqlitePool,
    run: &RunRow,
    batch_size: usize,
) -> Result<Vec<(i64, f64)>> {
    // Base scores cover every playable Track so an excluded Track can still be
    // an anchor. Only the materialized candidate ordering omits active feedback
    // exclusions; keyset cursors always refer to the last eligible row.
    if let Some(cursor_score) = run.order_cursor_score {
        let sql = format!(
            "SELECT s.track_id, s.base_score FROM up_next_base_scores s \
             JOIN tracks t ON t.id = s.track_id \
             WHERE s.run_id = ? AND {ELIGIBLE_TRACK_SQL} \
               AND (s.base_score < ? OR (s.base_score = ? AND s.track_id > ?)) \
             ORDER BY s.base_score DESC, s.track_id ASC LIMIT ?"
        );
        sqlx::query_as::<_, (i64, f64)>(&sql)
            .bind(run.id)
            .bind(run.user_id)
            .bind(cursor_score)
            .bind(cursor_score)
            .bind(run.order_cursor_track_id)
            .bind(batch_size as i64)
            .fetch_all(pool)
            .await
            .context("failed to load resumed Up Next base-order batch")
    } else {
        let sql = format!(
            "SELECT s.track_id, s.base_score FROM up_next_base_scores s \
             JOIN tracks t ON t.id = s.track_id \
             WHERE s.run_id = ? AND {ELIGIBLE_TRACK_SQL} \
             ORDER BY s.base_score DESC, s.track_id ASC LIMIT ?"
        );
        sqlx::query_as::<_, (i64, f64)>(&sql)
            .bind(run.id)
            .bind(run.user_id)
            .bind(batch_size as i64)
            .fetch_all(pool)
            .await
            .context("failed to load initial Up Next base-order batch")
    }
}

async fn ensure_base_order(
    pool: &SqlitePool,
    run_id: i64,
    options: &UpNextOptions,
    worker_token: &str,
) -> Result<()> {
    let mut gate_index = 0usize;
    loop {
        let run = load_run(pool, run_id)
            .await?
            .ok_or_else(|| anyhow!("Up Next run {run_id} disappeared"))?;
        if run.order_ready == 1 {
            return Ok(());
        }
        let batch = load_base_order_batch(pool, &run, options.batch_size).await?;
        if batch.is_empty() {
            let mut tx = crate::db::begin_immediate(pool).await?;
            if !run_is_processable(&mut tx, &run, worker_token).await? {
                tx.rollback().await?;
                return Err(anyhow!(Superseded));
            }
            let sql = format!(
                "SELECT \
                   (SELECT COUNT(*) FROM up_next_base_scores s \
                    JOIN tracks t ON t.id = s.track_id \
                    WHERE s.run_id = ? AND {ELIGIBLE_TRACK_SQL}), \
                   (SELECT COUNT(*) FROM up_next_base_order WHERE run_id = ?)"
            );
            let (expected, actual) = sqlx::query_as::<_, (i64, i64)>(&sql)
                .bind(run_id)
                .bind(run.user_id)
                .bind(run_id)
                .fetch_one(&mut *tx)
                .await?;
            if expected != actual {
                anyhow::bail!("Up Next base ordering stored {actual} of {expected} Tracks");
            }
            sqlx::query(
                "UPDATE up_next_runs SET order_ready = 1, \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
                 WHERE id = ? AND worker_token = ?",
            )
            .bind(run_id)
            .bind(worker_token)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(());
        }

        let last = batch.last().expect("nonempty batch");
        let mut tx = crate::db::begin_immediate(pool).await?;
        if !run_is_processable(&mut tx, &run, worker_token).await? {
            tx.rollback().await?;
            return Err(anyhow!(Superseded));
        }
        let mut insert = QueryBuilder::<Sqlite>::new(
            "INSERT INTO up_next_base_order (run_id, position, track_id, base_score) ",
        );
        insert.push_values(
            batch.iter().enumerate(),
            |mut values, (offset, (track_id, score))| {
                values
                    .push_bind(run_id)
                    .push_bind(run.ordered_tracks + offset as i64)
                    .push_bind(*track_id)
                    .push_bind(*score);
            },
        );
        insert.build().execute(&mut *tx).await?;
        let updated = sqlx::query(
            "UPDATE up_next_runs SET \
                ordered_tracks = ordered_tracks + ?, order_cursor_score = ?, \
                order_cursor_track_id = ?, \
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ? AND worker_token = ? AND ordered_tracks = ? \
               AND order_cursor_track_id = ?",
        )
        .bind(batch.len() as i64)
        .bind(last.1)
        .bind(last.0)
        .bind(run_id)
        .bind(worker_token)
        .bind(run.ordered_tracks)
        .bind(run.order_cursor_track_id)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            tx.rollback().await?;
            return Err(anyhow!(Superseded));
        }
        tx.commit().await?;

        wait_for_test_gate(options, gate_index, "order-", worker_token).await?;
        gate_index += 1;
        if !options.batch_delay.is_zero() {
            tokio::time::sleep(options.batch_delay).await;
        }
    }
}

async fn wait_for_prepare_test_gate(options: &UpNextOptions, worker_token: &str) -> Result<()> {
    let Some(dir) = &options.test_gate_dir else {
        return Ok(());
    };
    std::fs::create_dir_all(dir)?;
    if !dir.join("prepare-gate-enabled").exists() {
        return Ok(());
    }
    let waiting = dir.join(format!("prepare-waiting-{worker_token}"));
    let release = dir.join(format!("prepare-release-{worker_token}"));
    std::fs::write(&waiting, b"waiting")?;
    while !release.exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

fn mark_prepare_finished(options: &UpNextOptions, worker_token: &str) -> Result<()> {
    if let Some(dir) = &options.test_gate_dir
        && dir.join("prepare-gate-enabled").exists()
    {
        std::fs::write(
            dir.join(format!("prepare-finished-{worker_token}")),
            b"finished",
        )?;
    }
    Ok(())
}

async fn wait_for_test_gate(
    options: &UpNextOptions,
    index: usize,
    prefix: &str,
    worker_token: &str,
) -> Result<()> {
    let Some(dir) = &options.test_gate_dir else {
        return Ok(());
    };
    std::fs::create_dir_all(dir).with_context(|| {
        format!(
            "failed to create Up Next test gate directory {}",
            dir.display()
        )
    })?;
    let waiting = dir.join(format!("{prefix}waiting-{index}"));
    let release = dir.join(format!("{prefix}release-{index}"));
    std::fs::write(&waiting, b"waiting").with_context(|| {
        format!(
            "failed to write Up Next test gate marker {}",
            waiting.display()
        )
    })?;
    while !release.exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let failure = dir.join(format!("{prefix}fail-{worker_token}-{index}"));
    if failure.exists() {
        anyhow::bail!("injected Up Next failure for attempt {worker_token}");
    }
    Ok(())
}

async fn complete_if_drained(pool: &SqlitePool, run: &RunRow, worker_token: &str) -> Result<()> {
    let mut tx = crate::db::begin_immediate(pool).await?;
    if !run_is_processable(&mut tx, run, worker_token).await? {
        tx.rollback().await?;
        return Err(anyhow!(Superseded));
    }
    sqlx::query(
        "UPDATE up_next_runs SET status = 'completed', \
         finished_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
         WHERE id = ? AND worker_token = ?",
    )
    .bind(run.id)
    .bind(worker_token)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn process_anchor_batches(
    pool: &SqlitePool,
    run_id: i64,
    options: &UpNextOptions,
    worker_token: &str,
) -> Result<()> {
    let max_track_id = sqlx::query_scalar::<_, i64>("SELECT COALESCE(MAX(id), 0) FROM tracks")
        .fetch_one(pool)
        .await?;
    let mut gate_index = 0usize;
    loop {
        let run = load_run(pool, run_id)
            .await?
            .ok_or_else(|| anyhow!("Up Next run {run_id} disappeared"))?;
        if run.status == "completed" {
            return Ok(());
        }
        let batch =
            sqlx::query_as::<_, (i64,)>("SELECT id FROM tracks WHERE id > ? ORDER BY id LIMIT ?")
                .bind(run.last_track_id)
                .bind(options.batch_size as i64)
                .fetch_all(pool)
                .await
                .context("failed to load Up Next anchor batch")?;
        if batch.is_empty() {
            complete_if_drained(pool, &run, worker_token).await?;
            return Ok(());
        }
        let final_batch = batch.last().is_some_and(|track| track.0 == max_track_id);
        let mut tx = crate::db::begin_immediate(pool).await?;
        if !run_is_processable(&mut tx, &run, worker_token).await? {
            tx.rollback().await?;
            return Err(anyhow!(Superseded));
        }
        let reused = sqlx::query_scalar::<_, i64>(
            "WITH batch AS (\
               SELECT id FROM tracks WHERE id > ? ORDER BY id LIMIT ?\
             ) \
             SELECT COUNT(*) FROM batch b \
             CROSS JOIN up_next_lists l \
             WHERE l.user_id = ? AND l.track_id = b.id AND l.run_id = ?",
        )
        .bind(run.last_track_id)
        .bind(options.batch_size as i64)
        .bind(run.user_id)
        .bind(run_id)
        .fetch_one(&mut *tx)
        .await?;

        // Preserve current lists and their candidates. When replacing a list,
        // retain its refill suffix only if every row is also the exact continuation
        // in the new run. Validation is all-or-nothing per anchor so a partial or
        // reordered suffix can never survive under the new list's provenance.
        sqlx::query(
            "WITH batch AS (\
               SELECT id FROM tracks WHERE id > ? ORDER BY id LIMIT ?\
             ), \
             replaced AS (\
               SELECT l.user_id, l.track_id AS anchor_track_id, \
                 old_run.candidate_limit AS old_candidate_limit \
               FROM up_next_lists l \
               JOIN up_next_runs old_run ON old_run.id = l.run_id \
               WHERE l.user_id = ? AND l.track_id IN (SELECT id FROM batch) \
                 AND l.run_id <> ?\
             ), \
             suffix_lists AS (\
               SELECT r.* FROM replaced r \
               WHERE EXISTS (\
                 SELECT 1 FROM up_next_candidates c \
                 WHERE c.user_id = r.user_id \
                   AND c.anchor_track_id = r.anchor_track_id \
                   AND c.position >= r.old_candidate_limit\
               )\
             ), \
             new_prefix AS (\
               SELECT r.user_id, r.anchor_track_id, COUNT(*) AS base_count \
               FROM suffix_lists r \
               CROSS JOIN tracks t ON t.id = r.anchor_track_id \
               CROSS JOIN media_files preferred \
                 ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id \
               CROSS JOIN up_next_base_scores anchor_score \
                 ON anchor_score.run_id = ? AND anchor_score.track_id = r.anchor_track_id \
               LEFT JOIN up_next_base_order anchor \
                 ON anchor.run_id = ? AND anchor.track_id = r.anchor_track_id \
               CROSS JOIN up_next_base_order candidate \
                 ON candidate.run_id = ? AND candidate.position <= ? \
               WHERE candidate.track_id <> r.anchor_track_id \
                 AND CASE WHEN anchor.track_id IS NULL THEN candidate.position \
                   ELSE candidate.position - (candidate.position > anchor.position) END < ? \
               GROUP BY r.user_id, r.anchor_track_id\
             ), \
             suffix_check AS (\
               SELECT r.user_id, r.anchor_track_id, r.old_candidate_limit, \
                 COUNT(c.position) AS suffix_rows, \
                 MIN(c.position) AS first_position, \
                 MAX(c.position) AS last_position, \
                 SUM(CASE WHEN candidate.track_id IS NULL THEN 1 ELSE 0 END) AS invalid_rows \
               FROM suffix_lists r \
               JOIN new_prefix np \
                 ON np.user_id = r.user_id AND np.anchor_track_id = r.anchor_track_id \
                AND np.base_count = r.old_candidate_limit \
               JOIN up_next_candidates c \
                 ON c.user_id = r.user_id AND c.anchor_track_id = r.anchor_track_id \
                AND c.position >= r.old_candidate_limit \
               LEFT JOIN up_next_base_order anchor \
                 ON anchor.run_id = ? AND anchor.track_id = r.anchor_track_id \
               LEFT JOIN up_next_base_order candidate \
                 ON candidate.run_id = ? AND candidate.track_id = c.candidate_track_id \
                AND candidate.base_score = c.score \
                AND c.position = CASE WHEN anchor.track_id IS NULL THEN candidate.position \
                  ELSE candidate.position - (candidate.position > anchor.position) END \
               GROUP BY r.user_id, r.anchor_track_id, r.old_candidate_limit\
             ), \
             valid_suffix AS (\
               SELECT user_id, anchor_track_id, old_candidate_limit \
               FROM suffix_check \
               WHERE first_position = old_candidate_limit \
                 AND last_position = old_candidate_limit + suffix_rows - 1 \
                 AND invalid_rows = 0\
             ) \
             DELETE FROM up_next_candidates \
             WHERE user_id = ? AND anchor_track_id IN (SELECT id FROM batch) \
               AND EXISTS (\
                 SELECT 1 FROM replaced r \
                 WHERE r.user_id = up_next_candidates.user_id \
                   AND r.anchor_track_id = up_next_candidates.anchor_track_id\
               ) \
               AND NOT EXISTS (\
                 SELECT 1 FROM valid_suffix v \
                 WHERE v.user_id = up_next_candidates.user_id \
                   AND v.anchor_track_id = up_next_candidates.anchor_track_id \
                   AND up_next_candidates.position >= v.old_candidate_limit\
               )",
        )
        .bind(run.last_track_id)
        .bind(options.batch_size as i64)
        .bind(run.user_id)
        .bind(run_id)
        .bind(run_id)
        .bind(run_id)
        .bind(run_id)
        .bind(options.candidate_limit as i64)
        .bind(options.candidate_limit as i64)
        .bind(run_id)
        .bind(run_id)
        .bind(run.user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "WITH batch AS (\
               SELECT id FROM tracks WHERE id > ? ORDER BY id LIMIT ?\
             ) \
             INSERT INTO up_next_lists (user_id, track_id, run_id, status, prepared_at) \
             SELECT ?, t.id, ?, \
               CASE WHEN preferred.id IS NULL THEN 'unavailable' ELSE 'ready' END, \
               strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             FROM batch b \
             CROSS JOIN tracks t ON t.id = b.id \
             LEFT JOIN media_files preferred \
               ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id \
             WHERE true \
             ON CONFLICT(user_id, track_id) DO UPDATE SET \
               run_id = excluded.run_id, status = excluded.status, \
               prepared_at = excluded.prepared_at \
             WHERE up_next_lists.run_id <> excluded.run_id",
        )
        .bind(run.last_track_id)
        .bind(options.batch_size as i64)
        .bind(run.user_id)
        .bind(run_id)
        .execute(&mut *tx)
        .await?;

        // Only eligible global positions 0..=limit can contribute to a prefix.
        // Included anchors shift later rows down one. An excluded anchor has a
        // base score but no candidate-order row, so the first `limit` eligible
        // rows are used unchanged and the excluded Track can still anchor Up Next.
        sqlx::query(
            "WITH batch AS (\
               SELECT id FROM tracks WHERE id > ? ORDER BY id LIMIT ?\
             ) \
             INSERT INTO up_next_candidates (\
               user_id, anchor_track_id, position, candidate_track_id, score\
             ) \
             SELECT al.user_id, al.track_id, \
               CASE WHEN anchor.track_id IS NULL THEN candidate.position \
                 ELSE candidate.position - (candidate.position > anchor.position) END, \
               candidate.track_id, candidate.base_score \
             FROM batch b \
             CROSS JOIN up_next_lists al \
               ON al.user_id = ? AND al.track_id = b.id \
              AND al.run_id = ? AND al.status = 'ready' \
             CROSS JOIN up_next_base_scores anchor_score \
               ON anchor_score.run_id = al.run_id AND anchor_score.track_id = al.track_id \
             LEFT JOIN up_next_base_order anchor \
               ON anchor.run_id = al.run_id AND anchor.track_id = al.track_id \
             CROSS JOIN up_next_base_order candidate \
               ON candidate.run_id = al.run_id AND candidate.position <= ? \
             WHERE candidate.track_id <> al.track_id \
               AND CASE WHEN anchor.track_id IS NULL THEN candidate.position \
                 ELSE candidate.position - (candidate.position > anchor.position) END < ? \
               AND NOT EXISTS (\
                 SELECT 1 FROM up_next_candidates existing \
                 WHERE existing.user_id = al.user_id \
                   AND existing.anchor_track_id = al.track_id \
                   AND existing.position < ?\
               )",
        )
        .bind(run.last_track_id)
        .bind(options.batch_size as i64)
        .bind(run.user_id)
        .bind(run_id)
        .bind(options.candidate_limit as i64)
        .bind(options.candidate_limit as i64)
        .bind(options.candidate_limit as i64)
        .execute(&mut *tx)
        .await?;

        let last_track_id = batch.last().expect("nonempty batch").0;
        sqlx::query(
            "UPDATE up_next_runs SET \
                completed_tracks = completed_tracks + ?, reused_tracks = reused_tracks + ?, \
                last_track_id = ?, status = ?, \
                finished_at = CASE WHEN ? = 'completed' \
                  THEN strftime('%Y-%m-%dT%H:%M:%fZ', 'now') ELSE NULL END, \
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE id = ? AND worker_token = ?",
        )
        .bind(batch.len() as i64)
        .bind(reused)
        .bind(last_track_id)
        .bind(if final_batch {
            "completed"
        } else {
            "processing"
        })
        .bind(if final_batch {
            "completed"
        } else {
            "processing"
        })
        .bind(run_id)
        .bind(worker_token)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        wait_for_test_gate(options, gate_index, "", worker_token).await?;
        gate_index += 1;
        if !options.batch_delay.is_zero() {
            tokio::time::sleep(options.batch_delay).await;
        }
        if final_batch {
            return Ok(());
        }
    }
}

async fn process_run(
    pool: &SqlitePool,
    run_id: i64,
    weights: &MixWeights,
    options: &UpNextOptions,
    worker_token: &str,
) -> Result<()> {
    let run = load_run(pool, run_id)
        .await?
        .ok_or_else(|| anyhow!("Up Next run {run_id} disappeared"))?;
    if run.worker_token.as_deref() != Some(worker_token) {
        return Err(anyhow!(Superseded));
    }
    score_batches(pool, run_id, weights, options, worker_token).await?;
    ensure_base_order(pool, run_id, options, worker_token).await?;
    process_anchor_batches(pool, run_id, options, worker_token).await
}

pub async fn process_after_scan(
    pool: &SqlitePool,
    weights: &MixWeights,
    options: &UpNextOptions,
    worker_token: &str,
) -> Result<()> {
    if options.batch_size == 0 || options.candidate_limit == 0 {
        anyhow::bail!("Up Next batch size and candidate limit must be positive");
    }
    let prepared = prepare_after_scan(pool, weights, options, worker_token).await;
    let (run_id, already_completed) = match prepared {
        Ok(prepared) => prepared,
        Err(error) if error.downcast_ref::<Superseded>().is_some() => return Ok(()),
        Err(error) => {
            let message = format!("{error:#}");
            if let Err(status_error) = mark_scan_failed(pool, worker_token, &message).await {
                tracing::error!(%status_error, "failed to record Up Next failure");
            }
            return Err(error);
        }
    };
    if already_completed {
        return Ok(());
    }
    match process_run(pool, run_id, weights, options, worker_token).await {
        Err(error) if error.downcast_ref::<Superseded>().is_some() => Ok(()),
        Err(error) => {
            let message = format!("{error:#}");
            if let Err(status_error) = mark_scan_failed(pool, worker_token, &message).await {
                tracing::error!(%status_error, "failed to record Up Next run failure");
            }
            Err(error)
        }
        Ok(()) => Ok(()),
    }
}

async fn prepare_after_scan(
    pool: &SqlitePool,
    weights: &MixWeights,
    options: &UpNextOptions,
    worker_token: &str,
) -> Result<(i64, bool)> {
    let user_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = ?")
        .bind(HOST_ROLE)
        .fetch_one(pool)
        .await
        .context("failed to load Host User for Up Next preparation")?;
    let scanner_generation = library_generation(pool).await?;
    let ranking_date = Utc::now().date_naive().to_string();
    let weights_hash = weights_fingerprint(weights)?;
    // Read feedback, corrected Metadata, and revision on the same side of every
    // input commit. prepare_run still fences a write that arrives after this
    // consistent tuple. The bound turns continuous changes into a visible failure.
    let mut attempts = 0usize;
    let (feedback_profile, correction_fingerprint, state) = loop {
        attempts += 1;
        let before = load_state(pool).await?;
        let profile = feedback::load_profile(pool, user_id)
            .await
            .map_err(|error| anyhow!(error.to_string()))?;
        let correction_fingerprint = corrections::correction_fingerprint(pool, user_id).await?;
        let after = load_state(pool).await?;
        if before.input_revision == after.input_revision {
            break (profile, correction_fingerprint, after);
        }
        if attempts >= MAX_RANKING_INPUT_ATTEMPTS {
            anyhow::bail!("ranking inputs changed repeatedly during Up Next preparation");
        }
    };
    // Corrected Metadata is an input even when there is no explicit feedback.
    // The policy version and content fingerprint make unchanged restart/reuse
    // deterministic while a correction forces a new prepared run.
    let feedback_fingerprint = feedback_profile.fingerprint();
    let input_fingerprint = if feedback_profile.is_empty() {
        fingerprint(&(
            RANKER_VERSION,
            &ranking_date,
            &weights_hash,
            CORRECTED_METADATA_POLICY_VERSION,
            &correction_fingerprint,
        ))?
    } else {
        fingerprint(&(
            RANKER_VERSION,
            &ranking_date,
            &weights_hash,
            &feedback_fingerprint,
            CORRECTED_METADATA_POLICY_VERSION,
            &correction_fingerprint,
        ))?
    };
    let input = RunInput {
        user_id,
        worker_token,
        scanner_generation: &scanner_generation,
        input_fingerprint: &input_fingerprint,
        input_revision: state.input_revision,
        ranking_date: &ranking_date,
        weights_hash: &weights_hash,
        feedback_fingerprint: &feedback_fingerprint,
    };
    wait_for_prepare_test_gate(options, worker_token).await?;
    let prepared = prepare_run(pool, &input, options).await;
    mark_prepare_finished(options, worker_token)?;
    prepared
}
