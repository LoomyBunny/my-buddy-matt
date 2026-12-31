use my_buddy_matt::feedback::{
    DIRECT_LIKE_BOOST, FeedbackSignal, GENRE_LIKE_BOOST_PER_TRACK, load_profile, set_track_feedback,
};
use my_buddy_matt::metadata_coverage::corrections::{
    CORRECTED_METADATA_POLICY_VERSION, CorrectionField, CorrectionInput, CorrectionOperation,
    correction_fingerprint, store_correction,
};
use my_buddy_matt::mixes::{
    MixCache, MixCandidate, MixKind, MixTrack, MixWeights, RecommendationSelection, SummaryWeights,
    daily_candidates, load_saved_mix, local_recommendations, save_candidate_for_playback,
};
use my_buddy_matt::{db, up_next};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tempfile::TempDir;

struct Fixture {
    _temp: TempDir,
    pool: SqlitePool,
    cache: MixCache,
    host_id: i64,
    member_id: i64,
    anchor: i64,
    target: i64,
    other: i64,
}

impl Fixture {
    async fn new() -> Self {
        std::fs::create_dir_all("/tmp/opencode").unwrap();
        let temp = tempfile::Builder::new()
            .prefix("corrected-recommendations-")
            .tempdir_in("/tmp/opencode")
            .unwrap();
        let data_dir = temp.path().join("data");
        let pool = db::open(&data_dir).await.unwrap();
        let host_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = 'host'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let member_id =
            sqlx::query("INSERT INTO users (display_name, role) VALUES ('Member', 'member')")
                .execute(&pool)
                .await
                .unwrap()
                .last_insert_rowid();
        let anchor = add_track(&pool, "Anchor", "Anchor Artist", "ambient").await;
        let target = add_track(&pool, "Target", "Target Artist", "rock").await;
        let other = add_track(&pool, "Other", "Other Artist", "jazz").await;
        Self {
            _temp: temp,
            pool,
            cache: MixCache::new(),
            host_id,
            member_id,
            anchor,
            target,
            other,
        }
    }
}

async fn add_track(pool: &SqlitePool, title: &str, artist: &str, genre: &str) -> i64 {
    let artist_id = sqlx::query("INSERT INTO artists (name) VALUES (?)")
        .bind(artist)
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

async fn local(
    pool: &SqlitePool,
    user_id: i64,
    anchor: i64,
    weights: &MixWeights,
) -> Vec<my_buddy_matt::mixes::PlayableTrack> {
    local_recommendations(
        pool,
        user_id,
        weights,
        RecommendationSelection::Track(anchor),
        anchor,
        &[],
        None,
    )
    .await
    .unwrap()
    .tracks
}

async fn daily(
    pool: &SqlitePool,
    cache: &MixCache,
    user_id: i64,
    weights: &MixWeights,
    refresh: bool,
) -> Vec<MixCandidate> {
    daily_candidates(pool, cache, user_id, weights, true, refresh)
        .await
        .unwrap()
}

fn discovery(candidates: &[MixCandidate]) -> &MixCandidate {
    candidates
        .iter()
        .find(|candidate| candidate.kind == MixKind::Discovery)
        .unwrap()
}

fn ids(tracks: &[my_buddy_matt::mixes::PlayableTrack]) -> Vec<i64> {
    tracks.iter().map(|track| track.id).collect()
}

fn mix_ids(candidate: &MixCandidate) -> Vec<i64> {
    candidate.tracks.iter().map(|track| track.id).collect()
}

async fn revision(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT input_revision FROM up_next_state WHERE id = 1")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn current_run(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT current_run_id FROM up_next_state WHERE id = 1")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn prepare(pool: &SqlitePool, weights: &MixWeights, token: &str) {
    up_next::mark_scan_started(pool, token).await.unwrap();
    up_next::process_after_scan(
        pool,
        weights,
        &up_next::UpNextOptions {
            batch_size: 2,
            candidate_limit: 25,
            ..Default::default()
        },
        token,
    )
    .await
    .unwrap();
}

async fn prepared(
    pool: &SqlitePool,
    user_id: i64,
    anchor: i64,
    weights: &MixWeights,
) -> up_next::PreparedUpNext {
    up_next::get_prepared_up_next(pool, user_id, anchor, weights)
        .await
        .unwrap()
        .unwrap()
}

fn correction(
    fixture: &Fixture,
    track_id: i64,
    field: CorrectionField,
    operation: CorrectionOperation,
    raw: &str,
    key: &str,
) -> CorrectionInput {
    CorrectionInput {
        track_id,
        user_id: fixture.host_id,
        field,
        value_key: None,
        operation,
        source: "integration-test".to_string(),
        raw_value: raw.to_string(),
        idempotency_key: key.to_string(),
        supersede: false,
    }
}

fn corrected_inputs(candidate: &MixCandidate) -> Value {
    serde_json::from_str::<Value>(&candidate.selection_inputs_json).unwrap()["corrected_metadata"]
        .clone()
}

fn saved_snapshot(tracks: &[MixTrack]) -> Value {
    Value::Array(
        tracks
            .iter()
            .map(|track| {
                json!({
                    "id": track.id,
                    "title": track.title,
                    "artist_names": track.artist_names,
                    "album_id": track.album_id,
                    "album_title": track.album_title,
                    "genres_display": track.genres_display,
                    "bpm_display": track.bpm_display,
                    "key_display": track.key_display,
                    "energy_display": track.energy_display,
                    "lufs_display": track.lufs_display,
                    "duration_ms": track.duration_ms,
                    "score": track.score,
                })
            })
            .collect(),
    )
}

#[tokio::test]
async fn corrected_policy_drives_local_daily_cache_and_stale_save_protection() {
    let fixture = Fixture::new().await;
    let weights = weights();
    let before_local = local(&fixture.pool, fixture.host_id, fixture.anchor, &weights).await;
    let before_daily = daily(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        &weights,
        false,
    )
    .await;
    let old_key = discovery(&before_daily).generation_key.clone();
    let old_ids = mix_ids(discovery(&before_daily));

    store_correction(
        &fixture.pool,
        &correction(
            &fixture,
            fixture.target,
            CorrectionField::Title,
            CorrectionOperation::Set,
            "Corrected Target",
            "policy-title",
        ),
    )
    .await
    .unwrap();
    store_correction(
        &fixture.pool,
        &correction(
            &fixture,
            fixture.target,
            CorrectionField::Genre,
            CorrectionOperation::Clear,
            "rock",
            "policy-clear-rock",
        ),
    )
    .await
    .unwrap();
    store_correction(
        &fixture.pool,
        &correction(
            &fixture,
            fixture.target,
            CorrectionField::Genre,
            CorrectionOperation::Set,
            "jazz",
            "policy-set-jazz",
        ),
    )
    .await
    .unwrap();

    let after_local = local(&fixture.pool, fixture.host_id, fixture.anchor, &weights).await;
    assert_eq!(ids(&after_local), ids(&before_local));
    assert_eq!(
        after_local
            .iter()
            .find(|track| track.id == fixture.target)
            .unwrap()
            .title,
        "Corrected Target"
    );
    let after_daily = daily(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        &weights,
        false,
    )
    .await;
    let after_discovery = discovery(&after_daily);
    assert_ne!(after_discovery.generation_key, old_key);
    assert_eq!(mix_ids(after_discovery), old_ids);
    let target = after_discovery
        .tracks
        .iter()
        .find(|track| track.id == fixture.target)
        .unwrap();
    assert_eq!(target.title, "Corrected Target");
    assert_eq!(target.genres_display, "jazz");
    let selection_inputs =
        serde_json::from_str::<Value>(&after_discovery.selection_inputs_json).unwrap();
    assert!(selection_inputs["genre_profile"].get("jazz").is_some());
    assert!(selection_inputs["genre_profile"].get("rock").is_none());
    let provenance = corrected_inputs(after_discovery);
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

    // The other User does not inherit the Host's overlay.
    let member_local = local(&fixture.pool, fixture.member_id, fixture.anchor, &weights).await;
    assert_eq!(
        member_local
            .iter()
            .find(|track| track.id == fixture.target)
            .unwrap()
            .title,
        "Target"
    );
    let member_daily = daily(
        &fixture.pool,
        &fixture.cache,
        fixture.member_id,
        &weights,
        false,
    )
    .await;
    assert_eq!(
        discovery(&member_daily)
            .tracks
            .iter()
            .find(|track| track.id == fixture.target)
            .unwrap()
            .genres_display,
        "rock"
    );

    let mixes_before = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mixes")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert!(
        save_candidate_for_playback(
            &fixture.pool,
            &fixture.cache,
            fixture.host_id,
            &old_key,
            fixture.target,
        )
        .await
        .is_err()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mixes")
            .fetch_one(&fixture.pool)
            .await
            .unwrap(),
        mixes_before
    );

    let saved = save_candidate_for_playback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        &after_discovery.generation_key,
        fixture.target,
    )
    .await
    .unwrap();
    assert!(saved.created);
    let saved_before = load_saved_mix(&fixture.pool, saved.mix_id, fixture.host_id)
        .await
        .unwrap()
        .unwrap();
    let before_snapshot = saved_snapshot(&saved_before.tracks);
    sqlx::query("UPDATE up_next_state SET scan_state = 'scanning' WHERE id = 1")
        .execute(&fixture.pool)
        .await
        .unwrap();
    let retry_during_scan = save_candidate_for_playback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        &after_discovery.generation_key,
        fixture.target,
    )
    .await
    .unwrap();
    sqlx::query("UPDATE up_next_state SET scan_state = 'idle' WHERE id = 1")
        .execute(&fixture.pool)
        .await
        .unwrap();
    assert!(!retry_during_scan.created);
    assert_eq!(retry_during_scan.mix_id, saved.mix_id);
    let mut later_correction = correction(
        &fixture,
        fixture.target,
        CorrectionField::Title,
        CorrectionOperation::Set,
        "Later Title",
        "policy-later-title",
    );
    later_correction.supersede = true;
    store_correction(&fixture.pool, &later_correction)
        .await
        .unwrap();
    let saved_after = load_saved_mix(&fixture.pool, saved.mix_id, fixture.host_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved_snapshot(&saved_after.tracks), before_snapshot);
    let regenerated = daily(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        &weights,
        false,
    )
    .await;
    assert_eq!(discovery(&regenerated).saved_mix_id, None);
    let manual_refresh = daily(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        &weights,
        true,
    )
    .await;
    let manual_key = discovery(&manual_refresh).generation_key.clone();
    assert_eq!(discovery(&manual_refresh).saved_mix_id, None);
    let retry = save_candidate_for_playback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        &after_discovery.generation_key,
        fixture.target,
    )
    .await
    .unwrap();
    assert!(!retry.created);
    assert_eq!(retry.mix_id, saved.mix_id);
    let after_retry = daily(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        &weights,
        false,
    )
    .await;
    assert_eq!(discovery(&after_retry).generation_key, manual_key);
    assert_eq!(discovery(&after_retry).saved_mix_id, None);
}

#[tokio::test]
async fn liked_genre_affinity_uses_corrections_without_changing_direct_feedback() {
    let fixture = Fixture::new().await;
    let weights = weights();
    set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target,
        FeedbackSignal::Like,
        Some("corrected:like"),
        Some(fixture.target),
    )
    .await
    .unwrap();
    let before_profile = load_profile(&fixture.pool, fixture.host_id).await.unwrap();
    assert_eq!(before_profile.liked_genre_counts.get("rock"), Some(&1));
    let before_local = local(&fixture.pool, fixture.host_id, fixture.anchor, &weights).await;
    let before_other_score = before_local
        .iter()
        .find(|track| track.id == fixture.other)
        .unwrap()
        .score;

    store_correction(
        &fixture.pool,
        &correction(
            &fixture,
            fixture.target,
            CorrectionField::Genre,
            CorrectionOperation::Clear,
            "rock",
            "feedback-clear-rock",
        ),
    )
    .await
    .unwrap();
    store_correction(
        &fixture.pool,
        &correction(
            &fixture,
            fixture.target,
            CorrectionField::Genre,
            CorrectionOperation::Set,
            "jazz",
            "feedback-set-jazz",
        ),
    )
    .await
    .unwrap();
    let after_profile = load_profile(&fixture.pool, fixture.host_id).await.unwrap();
    assert_eq!(after_profile.liked_genre_counts.get("jazz"), Some(&1));
    assert!(!after_profile.liked_genre_counts.contains_key("rock"));
    assert_eq!(
        after_profile.liked_artist_counts,
        before_profile.liked_artist_counts
    );
    assert_eq!(
        after_profile.affinity_boost(fixture.target, &[], &[]),
        DIRECT_LIKE_BOOST
    );
    let after_local = local(&fixture.pool, fixture.host_id, fixture.anchor, &weights).await;
    let after_other_score = after_local
        .iter()
        .find(|track| track.id == fixture.other)
        .unwrap()
        .score;
    assert!(
        (after_other_score - before_other_score - GENRE_LIKE_BOOST_PER_TRACK).abs() < 0.000_001
    );
}

#[tokio::test]
async fn worker_fingerprint_changes_for_corrections_and_reuses_unchanged_work() {
    let fixture = Fixture::new().await;
    let weights = weights();
    prepare(&fixture.pool, &weights, "corrected-worker-before").await;
    let first_run = current_run(&fixture.pool).await;
    let first = prepared(&fixture.pool, fixture.host_id, fixture.anchor, &weights).await;
    let first_fingerprint = first.provenance.as_ref().unwrap().input_fingerprint.clone();

    store_correction(
        &fixture.pool,
        &correction(
            &fixture,
            fixture.target,
            CorrectionField::Title,
            CorrectionOperation::Set,
            "Worker Corrected",
            "worker-title",
        ),
    )
    .await
    .unwrap();
    store_correction(
        &fixture.pool,
        &correction(
            &fixture,
            fixture.target,
            CorrectionField::Genre,
            CorrectionOperation::Clear,
            "rock",
            "worker-clear-rock",
        ),
    )
    .await
    .unwrap();
    store_correction(
        &fixture.pool,
        &correction(
            &fixture,
            fixture.target,
            CorrectionField::Genre,
            CorrectionOperation::Set,
            "jazz",
            "worker-set-jazz",
        ),
    )
    .await
    .unwrap();
    prepare(&fixture.pool, &weights, "corrected-worker-after").await;
    let second_run = current_run(&fixture.pool).await;
    assert_ne!(second_run, first_run);
    let second = prepared(&fixture.pool, fixture.host_id, fixture.anchor, &weights).await;
    let second_fingerprint = second
        .provenance
        .as_ref()
        .unwrap()
        .input_fingerprint
        .clone();
    assert_ne!(second_fingerprint, first_fingerprint);
    assert_eq!(
        second
            .candidates
            .iter()
            .find(|track| track.id == fixture.target)
            .unwrap()
            .title,
        "Worker Corrected"
    );
    let profile_genres = sqlx::query_as::<_, (String,)>(
        "SELECT normalized_value FROM up_next_genre_profile WHERE run_id = ?",
    )
    .bind(second_run)
    .fetch_all(&fixture.pool)
    .await
    .unwrap()
    .into_iter()
    .map(|row| row.0)
    .collect::<Vec<_>>();
    assert!(profile_genres.iter().any(|genre| genre == "jazz"));
    assert!(!profile_genres.iter().any(|genre| genre == "rock"));

    prepare(&fixture.pool, &weights, "corrected-worker-reuse").await;
    assert_eq!(current_run(&fixture.pool).await, second_run);
    let reused = prepared(&fixture.pool, fixture.host_id, fixture.anchor, &weights).await;
    assert_eq!(
        reused.provenance.as_ref().unwrap().input_fingerprint,
        second_fingerprint
    );
    assert_eq!(ids(&reused.candidates), ids(&second.candidates));
    assert_eq!(
        revision(&fixture.pool).await,
        second.provenance.as_ref().unwrap().input_revision
    );
}
