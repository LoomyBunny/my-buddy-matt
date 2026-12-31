mod common;

use my_buddy_matt::db;
use my_buddy_matt::mixes::{
    LocalRecommendationResponse, MixWeights, RecommendationSelection, SummaryWeights,
    local_recommendations,
};
use sqlx::SqlitePool;
use tempfile::TempDir;

struct Fixture {
    _temp: TempDir,
    pool: SqlitePool,
    host_id: i64,
    anchor: i64,
    similar: i64,
    dissimilar: i64,
    missing: i64,
}

impl Fixture {
    async fn new() -> Self {
        std::fs::create_dir_all("/tmp/opencode").unwrap();
        let temp = tempfile::Builder::new()
            .prefix("summary-similarity-")
            .tempdir_in("/tmp/opencode")
            .unwrap();
        let pool = db::open(&temp.path().join("data")).await.unwrap();
        let host_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = 'host'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let anchor = add_track(&pool, "Anchor").await;
        let similar = add_track(&pool, "Similar").await;
        let dissimilar = add_track(&pool, "Dissimilar").await;
        let missing = add_track(&pool, "Missing").await;

        // Anchor and Similar have nearly identical summary features.
        let similar_summary = summary_json(
            120.0,
            1.5,
            1500.0,
            3000.0,
            &[1.0, 2.0, 3.0],
            &[1.0, 0.0, 0.0],
        );
        let anchor_summary = summary_json(
            121.0,
            1.6,
            1550.0,
            3100.0,
            &[1.1, 2.1, 3.1],
            &[1.0, 0.0, 0.0],
        );
        // Dissimilar has extremely different features across all sub-signals.
        let dissimilar_summary = summary_json(
            200.0,
            0.1,
            8000.0,
            12000.0,
            &[900.0, 900.0, 900.0],
            &[0.0, 0.0, 1.0],
        );

        set_summary(&pool, anchor, Some(&anchor_summary)).await;
        set_summary(&pool, similar, Some(&similar_summary)).await;
        set_summary(&pool, dissimilar, Some(&dissimilar_summary)).await;
        set_summary(&pool, missing, None).await;

        Self {
            _temp: temp,
            pool,
            host_id,
            anchor,
            similar,
            dissimilar,
            missing,
        }
    }
}

fn summary_json(
    bpm: f64,
    danceability: f64,
    spectral_centroid: f64,
    spectral_rolloff: f64,
    mfcc_mean: &[f64],
    hpcp_mean: &[f64],
) -> String {
    serde_json::json!({
        "lowlevel": {
            "mfcc": {"mean": mfcc_mean},
            "spectral_centroid": {"mean": spectral_centroid},
            "spectral_rolloff": {"mean": spectral_rolloff}
        },
        "tonal": {
            "hpcp": {"mean": hpcp_mean}
        },
        "rhythm": {
            "bpm": bpm,
            "danceability": danceability
        }
    })
    .to_string()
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

async fn set_embedding(pool: &SqlitePool, track_id: i64, values: &[f32], model_sha256: &str) {
    let bytes = common::embedding_bytes(values);
    let provenance = common::embedding_provenance(model_sha256);
    sqlx::query(
        "UPDATE track_enrichment SET mean_embedding = ?, provenance_json = ? WHERE track_id = ?",
    )
    .bind(bytes)
    .bind(provenance)
    .bind(track_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn set_summary(pool: &SqlitePool, track_id: i64, summary_json: Option<&str>) {
    let media_id =
        sqlx::query_scalar::<_, i64>("SELECT preferred_media_file_id FROM tracks WHERE id = ?")
            .bind(track_id)
            .fetch_one(pool)
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO track_enrichment \
         (track_id, analyzer_name, analyzer_version, source_media_file_id, source_sha256, \
          music_extractor_summary_json) \
         VALUES (?, 'test', '1', ?, ?, ?)",
    )
    .bind(track_id)
    .bind(media_id)
    .bind("a".repeat(64))
    .bind(summary_json)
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
async fn summary_similarity_flows_from_sqlite_to_local_recommendations() {
    let fixture = Fixture::new().await;
    let mut enabled = weights();
    enabled.summary = 1.0;

    let ranked = recommend(&fixture, &enabled, &[]).await;
    // Similar should rank first (high similarity).
    assert_eq!(ids(&ranked)[0], fixture.similar);
    assert_eq!(
        ranked.returned_count, 3,
        "missing data never excludes Tracks"
    );
    // Find scores by track ID for robust comparison.
    let score_of = |id: i64| {
        ranked
            .tracks
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.score)
            .unwrap()
    };
    let similar_score = score_of(fixture.similar);
    let missing_score = score_of(fixture.missing);
    let dissimilar_score = score_of(fixture.dissimilar);
    assert!(
        similar_score > missing_score,
        "similar ({similar_score}) should score higher than neutral missing ({missing_score})"
    );
    assert!(
        similar_score > dissimilar_score,
        "similar ({similar_score}) should score higher than dissimilar ({dissimilar_score})"
    );
}

#[tokio::test]
async fn combined_score_includes_embedding_and_summary_contributions() {
    let fixture = Fixture::new().await;
    let model = "a".repeat(64);
    set_embedding(&fixture.pool, fixture.anchor, &[1.0, 0.0], &model).await;
    set_embedding(&fixture.pool, fixture.similar, &[-1.0, 0.0], &model).await;
    set_embedding(&fixture.pool, fixture.dissimilar, &[1.0, 0.0], &model).await;

    let mut embedding_only = weights();
    embedding_only.embedding = 0.60;
    let mut summary_only = weights();
    summary_only.summary = 0.25;
    summary_only.summary_weights = SummaryWeights {
        mfcc: 0.25,
        chroma: 0.25,
        spectral: 0.25,
        rhythm: 0.0,
    };
    let mut combined_weights = summary_only.clone();
    combined_weights.embedding = 0.60;

    for (track_id, other_id) in [
        (fixture.similar, fixture.dissimilar),
        (fixture.dissimilar, fixture.similar),
    ] {
        // One candidate per request keeps every score anchored to the same
        // current Track; greedy second-position contexts are not comparable.
        let excluded = &[fixture.missing, other_id];
        let embedding = recommend(&fixture, &embedding_only, excluded).await;
        let summary = recommend(&fixture, &summary_only, excluded).await;
        let combined_response = recommend(&fixture, &combined_weights, excluded).await;
        assert_eq!(combined_response.returned_count, 1);
        let track = &combined_response.tracks[0];
        assert_eq!(track.id, track_id);
        let embedding_score = embedding.tracks[0].score;
        let summary_score = summary.tracks[0].score;
        assert!(
            (track.score - (embedding_score + summary_score)).abs() < 1e-12,
            "Track {} combined score {} must include embedding {} and summary {}",
            track.id,
            track.score,
            embedding_score,
            summary_score
        );
    }
}

#[tokio::test]
async fn zero_summary_weight_preserves_original_response_exactly() {
    let fixture = Fixture::new().await;
    let disabled = weights();

    let with_summaries = recommend(&fixture, &disabled, &[]).await;

    // Remove all summary data and confirm the response is byte-for-byte identical.
    sqlx::query("UPDATE track_enrichment SET music_extractor_summary_json = NULL")
        .execute(&fixture.pool)
        .await
        .unwrap();
    let without_summaries = recommend(&fixture, &disabled, &[]).await;

    assert_eq!(
        serde_json::to_value(&with_summaries.tracks).unwrap(),
        serde_json::to_value(&without_summaries.tracks).unwrap(),
        "zero weight ignores summary JSON and preserves the original Track response exactly"
    );
}

#[tokio::test]
async fn summary_sub_weights_are_configurable() {
    let fixture = Fixture::new().await;

    // Only MFCC enabled - similar and anchor have close MFCC values.
    let mut mfcc_only = weights();
    mfcc_only.summary = 1.0;
    mfcc_only.summary_weights = SummaryWeights {
        mfcc: 1.0,
        chroma: 0.0,
        spectral: 0.0,
        rhythm: 0.0,
    };
    let ranked = recommend(&fixture, &mfcc_only, &[]).await;
    assert_eq!(ids(&ranked)[0], fixture.similar);

    // Only rhythm enabled - similar has close BPM/danceability.
    let mut rhythm_only = weights();
    rhythm_only.summary = 1.0;
    rhythm_only.summary_weights = SummaryWeights {
        mfcc: 0.0,
        chroma: 0.0,
        spectral: 0.0,
        rhythm: 1.0,
    };
    let ranked = recommend(&fixture, &rhythm_only, &[]).await;
    assert_eq!(ids(&ranked)[0], fixture.similar);
}

#[tokio::test]
async fn missing_summary_data_receives_neutral_score() {
    let fixture = Fixture::new().await;
    let mut enabled = weights();
    enabled.summary = 1.0;

    // Exclude similar and dissimilar, leaving only the missing track.
    let ranked = recommend(&fixture, &enabled, &[fixture.similar, fixture.dissimilar]).await;
    assert_eq!(ids(&ranked), vec![fixture.missing]);
    // With all other weights at 0, the score should be exactly the neutral 0.5.
    assert_eq!(ranked.tracks[0].score, 0.5);
}
