use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::time::Duration;

use crate::db;
use crate::metadata_coverage::corrections::{
    CORRECTED_METADATA_POLICY_VERSION, CorrectionField, CorrectionInput, CorrectionOperation,
    correction_fingerprint, store_correction,
};
use tempfile::TempDir;

struct Fixture {
    _temp: TempDir,
    pool: SqlitePool,
    host_id: i64,
    target: i64,
}

impl Fixture {
    async fn new() -> Self {
        std::fs::create_dir_all("/tmp/opencode").unwrap();
        let temp = tempfile::Builder::new()
            .prefix("mix-generation-fence-")
            .tempdir_in("/tmp/opencode")
            .unwrap();
        let pool = db::open(&temp.path().join("data")).await.unwrap();
        let host_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = 'host'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let _anchor = add_track(&pool, "Anchor", "ambient").await;
        let target = add_track(&pool, "Target", "rock").await;
        Self {
            _temp: temp,
            pool,
            host_id,
            target,
        }
    }
}

async fn add_track(pool: &SqlitePool, title: &str, genre: &str) -> i64 {
    let artist_id = sqlx::query("INSERT INTO artists (name) VALUES (?)")
        .bind(format!("{title} Artist"))
        .execute(pool)
        .await
        .unwrap()
        .last_insert_rowid();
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
         VALUES (NULL, ?, ?, ?, ?, 180000)",
    )
    .bind(format!("v1|{title}"))
    .bind(title)
    .bind(album_id)
    .bind(genre)
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid();
    let media_id = sqlx::query(
        "INSERT INTO media_files \
         (track_id, path, file_size, modified_ns, fidelity_rank, genres_version, identifier_version) \
         VALUES (?, ?, 1, 1, 1, 1, 1)",
    )
    .bind(track_id)
    .bind(format!("{title}.flac"))
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid();
    sqlx::query("UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?")
        .bind(media_id)
        .bind(track_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)")
        .bind(track_id)
        .bind(artist_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO track_genres (track_id, normalized_value, source) VALUES (?, ?, 'test')",
    )
    .bind(track_id)
    .bind(genre)
    .execute(pool)
    .await
    .unwrap();
    track_id
}

fn weights() -> MixWeights {
    MixWeights {
        genre: 0.0,
        history: 0.0,
        sonic: 0.0,
        embedding: 0.0,
        summary: 0.0,
        summary_weights: SummaryWeights::default(),
        diversity: 0.0,
    }
}

fn discovery(candidates: &[MixCandidate]) -> &MixCandidate {
    candidates
        .iter()
        .find(|candidate| candidate.kind == MixKind::Discovery)
        .unwrap()
}

fn correction(fixture: &Fixture, raw: &str, key: &str, supersede: bool) -> CorrectionInput {
    CorrectionInput {
        track_id: fixture.target,
        user_id: fixture.host_id,
        field: CorrectionField::Title,
        value_key: None,
        operation: CorrectionOperation::Set,
        source: "generation-fence-test".to_string(),
        raw_value: raw.to_string(),
        idempotency_key: key.to_string(),
        supersede,
    }
}

async fn revision(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT input_revision FROM up_next_state WHERE id = 1")
        .fetch_one(pool)
        .await
        .unwrap()
}

fn corrected_inputs(candidate: &MixCandidate) -> Value {
    serde_json::from_str::<Value>(&candidate.selection_inputs_json).unwrap()["corrected_metadata"]
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn correction_before_install_retries_with_new_provenance() {
    let fixture = Fixture::new().await;
    let cache = Arc::new(MixCache::new());
    let weights = weights();
    let before = daily_candidates(
        &fixture.pool,
        cache.as_ref(),
        fixture.host_id,
        &weights,
        true,
        false,
    )
    .await
    .unwrap();
    let old_key = discovery(&before).generation_key.clone();

    let (entered_tx, mut entered_rx) = tokio::sync::mpsc::unbounded_channel::<usize>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let calls = Arc::new(AtomicUsize::new(0));
    let hook_calls = calls.clone();
    let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        if hook_calls.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
            entered_tx.send(0).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
        }
    });
    let pool = fixture.pool.clone();
    let task_cache = cache.clone();
    let task_weights = weights.clone();
    let host_id = fixture.host_id;
    let task = tokio::spawn(DAILY_GENERATION_HOOK.scope(hook, async move {
        daily_candidates(
            &pool,
            task_cache.as_ref(),
            host_id,
            &task_weights,
            true,
            true,
        )
        .await
    }));

    let seen = tokio::time::timeout(Duration::from_secs(10), entered_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(seen, 0);
    store_correction(
        &fixture.pool,
        &correction(
            &fixture,
            "Corrected During Generation",
            "generation-title",
            false,
        ),
    )
    .await
    .unwrap();
    release_tx.send(()).unwrap();
    let after = task.await.unwrap().unwrap();
    assert_eq!(
        calls.load(AtomicOrdering::SeqCst),
        2,
        "the first attempt was retried"
    );

    let candidate = discovery(&after);
    assert_ne!(candidate.generation_key, old_key);
    assert_eq!(
        candidate
            .tracks
            .iter()
            .find(|track| track.id == fixture.target)
            .unwrap()
            .title,
        "Corrected During Generation"
    );
    let provenance = corrected_inputs(candidate);
    assert_eq!(
        provenance["policy_version"],
        CORRECTED_METADATA_POLICY_VERSION
    );
    assert_eq!(
        provenance["fingerprint"],
        correction_fingerprint(&fixture.pool, fixture.host_id)
            .await
            .unwrap()
    );
    assert_eq!(provenance["input_revision"], revision(&fixture.pool).await);

    // The retry installed the new generation, and an unchanged read reuses it.
    let cached = daily_candidates(
        &fixture.pool,
        cache.as_ref(),
        fixture.host_id,
        &weights,
        true,
        false,
    )
    .await
    .unwrap();
    assert_eq!(discovery(&cached).generation_key, candidate.generation_key);
    assert!(
        save_candidate_for_playback(
            &fixture.pool,
            cache.as_ref(),
            fixture.host_id,
            &old_key,
            fixture.target,
        )
        .await
        .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_input_changes_stop_after_the_deterministic_bound() {
    let fixture = Fixture::new().await;
    let cache = Arc::new(MixCache::new());
    let weights = weights();
    let (entered_tx, mut entered_rx) = tokio::sync::mpsc::unbounded_channel::<usize>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let calls = Arc::new(AtomicUsize::new(0));
    let hook_calls = calls.clone();
    let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let attempt = hook_calls.fetch_add(1, AtomicOrdering::SeqCst);
        entered_tx.send(attempt).unwrap();
        release_rx.lock().unwrap().recv().unwrap();
    });
    let pool = fixture.pool.clone();
    let task_cache = cache.clone();
    let task_weights = weights.clone();
    let host_id = fixture.host_id;
    let task = tokio::spawn(DAILY_GENERATION_HOOK.scope(hook, async move {
        daily_candidates(
            &pool,
            task_cache.as_ref(),
            host_id,
            &task_weights,
            true,
            true,
        )
        .await
    }));

    for attempt in 0..MAX_INPUT_ATTEMPTS {
        let seen = tokio::time::timeout(Duration::from_secs(10), entered_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(seen, attempt);
        store_correction(
            &fixture.pool,
            &correction(
                &fixture,
                &format!("Changing Title {attempt}"),
                &format!("bounded-title-{attempt}"),
                attempt > 0,
            ),
        )
        .await
        .unwrap();
        release_tx.send(()).unwrap();
    }
    let result = task.await.unwrap();
    assert!(result.is_err());
    assert_eq!(calls.load(AtomicOrdering::SeqCst), MAX_INPUT_ATTEMPTS);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("changed repeatedly")
    );
}
