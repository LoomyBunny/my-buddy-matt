use my_buddy_matt::db;
use my_buddy_matt::mixes::{
    DailyGenerationTime, LocalRecommendationResponse, MixCache, MixCandidate, MixKind, MixWeights,
    RecommendationSelection, SummaryWeights, daily_candidates_at, local_recommendations,
};
use sqlx::SqlitePool;
use tempfile::TempDir;

const EMBEDDING_DIMENSIONS: usize = 1280;

struct Fixture {
    _temp: TempDir,
    pool: SqlitePool,
    host_id: i64,
    anchor: i64,
    opposite: i64,
    missing: i64,
    similar: i64,
}

impl Fixture {
    async fn new() -> Self {
        std::fs::create_dir_all("/tmp/opencode").unwrap();
        let temp = tempfile::Builder::new()
            .prefix("embedding-similarity-")
            .tempdir_in("/tmp/opencode")
            .unwrap();
        let pool = db::open(&temp.path().join("data")).await.unwrap();
        let host_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = 'host'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let anchor = add_track(&pool, "Anchor").await;
        let opposite = add_track(&pool, "Opposite").await;
        let missing = add_track(&pool, "Missing").await;
        let similar = add_track(&pool, "Similar").await;
        set_embedding(&pool, anchor, Some(&[1.0, 0.0]), "test-model").await;
        set_embedding(&pool, opposite, Some(&[-1.0, 0.0]), "test-model").await;
        set_embedding(&pool, missing, None, "test-model").await;
        set_embedding(&pool, similar, Some(&[1.0, 0.0]), "test-model").await;
        Self {
            _temp: temp,
            pool,
            host_id,
            anchor,
            opposite,
            missing,
            similar,
        }
    }
}

async fn add_track(pool: &SqlitePool, title: &str) -> i64 {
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
         VALUES (NULL, ?, ?, ?, 'rock', 180000)",
    )
    .bind(format!("v1|{title}"))
    .bind(title)
    .bind(album_id)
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
    track_id
}

async fn set_embedding(
    pool: &SqlitePool,
    track_id: i64,
    values: Option<&[f32]>,
    model_sha256: &str,
) {
    let media_id =
        sqlx::query_scalar::<_, i64>("SELECT preferred_media_file_id FROM tracks WHERE id = ?")
            .bind(track_id)
            .fetch_one(pool)
            .await
            .unwrap();
    let bytes = values.map(|values| {
        let mut embedding = vec![0.0; EMBEDDING_DIMENSIONS];
        embedding[..values.len()].copy_from_slice(values);
        embedding
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<_>>()
    });
    sqlx::query(
        "INSERT INTO track_enrichment \
         (track_id, analyzer_name, analyzer_version, source_media_file_id, source_sha256, \
          mean_embedding, provenance_json) \
         VALUES (?, 'test', '1', ?, ?, ?, ?)",
    )
    .bind(track_id)
    .bind(media_id)
    .bind("a".repeat(64))
    .bind(bytes)
    .bind(serde_json::json!({"models": {"embedding": {"sha256": model_sha256}}}).to_string())
    .execute(pool)
    .await
    .unwrap();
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

async fn recommend(
    fixture: &Fixture,
    weights: &MixWeights,
    excluded_track_ids: &[i64],
) -> LocalRecommendationResponse {
    local_recommendations(
        &fixture.pool,
        fixture.host_id,
        weights,
        RecommendationSelection::Track(fixture.anchor),
        fixture.anchor,
        excluded_track_ids,
        None,
    )
    .await
    .unwrap()
}

fn ids(response: &LocalRecommendationResponse) -> Vec<i64> {
    response
        .tracks
        .iter()
        .map(|track| track.id)
        .collect::<Vec<_>>()
}

#[tokio::test]
async fn embedding_similarity_flows_from_sqlite_to_local_recommendations() {
    let fixture = Fixture::new().await;
    let mut enabled = weights();
    enabled.embedding = 1.0;

    let ranked = recommend(&fixture, &enabled, &[]).await;
    assert_eq!(
        ids(&ranked),
        vec![fixture.similar, fixture.missing, fixture.opposite]
    );
    assert_eq!(ranked.tracks[0].score, 1.0);
    assert_eq!(ranked.tracks[1].score, 0.5);
    assert_eq!(
        ranked.returned_count, 3,
        "missing data never excludes Tracks"
    );

    let opposite_only = recommend(&fixture, &enabled, &[fixture.missing, fixture.similar]).await;
    assert_eq!(ids(&opposite_only), vec![fixture.opposite]);
    assert_eq!(opposite_only.tracks[0].score, 0.0);

    let missing_only = recommend(&fixture, &enabled, &[fixture.opposite, fixture.similar]).await;
    assert_eq!(ids(&missing_only), vec![fixture.missing]);
    assert_eq!(missing_only.tracks[0].score, 0.5);

    let disabled = weights();
    let with_embeddings = recommend(&fixture, &disabled, &[]).await;
    assert_eq!(
        ids(&with_embeddings),
        vec![fixture.opposite, fixture.missing, fixture.similar]
    );
    assert!(
        with_embeddings
            .tracks
            .iter()
            .all(|track| track.score == 0.0)
    );

    sqlx::query("UPDATE track_enrichment SET mean_embedding = NULL")
        .execute(&fixture.pool)
        .await
        .unwrap();
    let without_embeddings = recommend(&fixture, &disabled, &[]).await;
    assert_eq!(
        serde_json::to_value(&with_embeddings.tracks).unwrap(),
        serde_json::to_value(&without_embeddings.tracks).unwrap(),
        "zero weight ignores embedding BLOBs and preserves the original Track response exactly"
    );
}

#[derive(Debug, PartialEq)]
struct DailySnapshot {
    kind: MixKind,
    selection_inputs_json: String,
    weights_json: String,
    tracks: Vec<(i64, f64, String)>,
}

fn daily_snapshot(candidates: &[MixCandidate]) -> Vec<DailySnapshot> {
    candidates
        .iter()
        .map(|candidate| DailySnapshot {
            kind: candidate.kind,
            selection_inputs_json: candidate.selection_inputs_json.clone(),
            weights_json: candidate.weights_json.clone(),
            tracks: candidate
                .tracks
                .iter()
                .map(|track| (track.id, track.score, track.score_display.clone()))
                .collect(),
        })
        .collect()
}

fn mix_ids(candidate: &MixCandidate) -> Vec<i64> {
    candidate
        .tracks
        .iter()
        .map(|track| track.id)
        .collect::<Vec<_>>()
}

fn mix_candidate(candidates: &[MixCandidate], kind: MixKind) -> &MixCandidate {
    candidates
        .iter()
        .find(|candidate| candidate.kind == kind)
        .unwrap()
}

async fn daily(
    fixture: &Fixture,
    weights: &MixWeights,
    generation: &DailyGenerationTime,
) -> Vec<MixCandidate> {
    daily_candidates_at(
        &fixture.pool,
        &MixCache::new(),
        fixture.host_id,
        weights,
        true,
        true,
        generation,
    )
    .await
    .unwrap()
}

async fn add_full_listen(fixture: &Fixture, track_id: i64, crossed_at: &str) {
    let (album_id, media_id, title, artist, album_title, path) =
        sqlx::query_as::<_, (i64, i64, String, String, String, String)>(
            "SELECT t.album_id, t.preferred_media_file_id, t.title, ar.name, a.title, m.path \
         FROM tracks t \
         JOIN albums a ON a.id = t.album_id \
         JOIN artists ar ON ar.id = a.album_artist_id \
         JOIN media_files m ON m.id = t.preferred_media_file_id \
         WHERE t.id = ?",
        )
        .bind(track_id)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO playback_sessions \
         (user_id, id, selection_kind, selected_track_id, selection_title, starting_track_id, \
          starting_track_playback_id, starting_track_title, starting_track_artist_names, \
          started_at, metadata_hash) \
         VALUES (?, ?, 'track', ?, ?, ?, 'embedding-playback', ?, ?, ?, 'test')",
    )
    .bind(fixture.host_id)
    .bind("embedding-session")
    .bind(track_id)
    .bind(&title)
    .bind(track_id)
    .bind(&title)
    .bind(&artist)
    .bind(crossed_at)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO track_full_listens \
         (user_id, session_id, track_playback_id, track_id, album_id, media_file_id, \
          track_title, track_artist_names, album_title, media_file_path, duration_ms, \
          reported_duration_ms, duration_source, listened_ms, position_ms, crossed_at, request_hash) \
         VALUES (?, ?, 'embedding-playback', ?, ?, ?, ?, ?, ?, ?, 180000, 180000, \
                 'library', 180000, 180000, ?, 'embedding-request')",
    )
    .bind(fixture.host_id)
    .bind("embedding-session")
    .bind(track_id)
    .bind(album_id)
    .bind(media_id)
    .bind(&title)
    .bind(&artist)
    .bind(&album_title)
    .bind(&path)
    .bind(crossed_at)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn daily_mixes_score_fill_tracks_and_preserve_legacy_default_output() {
    let fixture = Fixture::new().await;
    let now = chrono::Utc::now();
    let crossed_at = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    add_full_listen(&fixture, fixture.anchor, &crossed_at).await;
    let generation = DailyGenerationTime {
        day: now.date_naive().to_string(),
        now,
    };

    let mut enabled = weights();
    enabled.embedding = 1.0;
    let enabled_candidates = daily(&fixture, &enabled, &generation).await;
    for kind in [MixKind::Popular30, MixKind::DeepCuts] {
        assert_eq!(
            mix_ids(mix_candidate(&enabled_candidates, kind)),
            vec![
                fixture.anchor,
                fixture.similar,
                fixture.missing,
                fixture.opposite
            ],
            "{kind:?} must rank fill Tracks with embedding similarity"
        );
    }
    let popular = mix_candidate(&enabled_candidates, MixKind::Popular30);
    let inputs: serde_json::Value = serde_json::from_str(&popular.selection_inputs_json).unwrap();
    assert_eq!(
        inputs["embedding"]["models"][0]["sha256"],
        serde_json::json!("test-model")
    );
    assert_eq!(
        inputs["embedding"]["models"][0]["track_count"],
        serde_json::json!(3)
    );
    let enabled_weights: serde_json::Value = serde_json::from_str(&popular.weights_json).unwrap();
    assert_eq!(enabled_weights["embedding"], serde_json::json!(1.0));

    let disabled = weights();
    let disabled_candidates = daily(&fixture, &disabled, &generation).await;
    for candidate in &disabled_candidates {
        let inputs: serde_json::Value =
            serde_json::from_str(&candidate.selection_inputs_json).unwrap();
        assert!(inputs.get("embedding").is_none());
        let candidate_weights: serde_json::Value =
            serde_json::from_str(&candidate.weights_json).unwrap();
        assert_eq!(
            candidate_weights,
            serde_json::json!({
                "genre": 0.0,
                "history": 0.0,
                "sonic": 0.0,
                "diversity": 0.0,
            })
        );
    }
    let before = daily_snapshot(&disabled_candidates);

    sqlx::query("UPDATE track_enrichment SET mean_embedding = NULL")
        .execute(&fixture.pool)
        .await
        .unwrap();
    let without_embeddings = daily(&fixture, &disabled, &generation).await;
    assert_eq!(
        before,
        daily_snapshot(&without_embeddings),
        "zero weight preserves legacy Daily Mix JSON, scores, and ordering exactly"
    );
}
