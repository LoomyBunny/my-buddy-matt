//! Integration coverage for issue #31: anchor-aware prepared Up Next and the
//! unplayed-Track history correction. Fixtures are built with direct SQL (as
//! in recommendation_feedback.rs) so each test stays short and direct; the
//! assertions exercise the two public seams: prepared Up Next reads/refill
//! and stateless local recommendations.

use std::path::PathBuf;

use my_buddy_matt::feedback::{FeedbackSignal, set_track_feedback};
use my_buddy_matt::metadata_coverage::corrections::{
    CorrectionField, CorrectionInput, CorrectionOperation, store_correction,
};
use my_buddy_matt::mixes::{
    LocalRecommendationResponse, MixCache, MixWeights, PlayableTrack, RecommendationSelection,
    local_recommendations,
};
use my_buddy_matt::playback::FullListenRequest;
use my_buddy_matt::up_next::{PreparedUpNext, RefillError, RefillRequest, prepare_refill};
use my_buddy_matt::{db, up_next};
use sqlx::SqlitePool;
use tempfile::TempDir;

struct Fixture {
    _temp: TempDir,
    data_dir: PathBuf,
    pool: SqlitePool,
    host_id: i64,
}

impl Fixture {
    async fn new() -> Self {
        std::fs::create_dir_all("/tmp/opencode").unwrap();
        let temp = tempfile::Builder::new()
            .prefix("up-next-anchor-test-")
            .tempdir_in("/tmp/opencode")
            .unwrap();
        let data_dir = temp.path().join("data");
        let pool = db::open(&data_dir).await.unwrap();
        let host_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = 'host'")
            .fetch_one(&pool)
            .await
            .unwrap();
        Self {
            _temp: temp,
            data_dir,
            pool,
            host_id,
        }
    }

    /// Insert one playable Track with its own Album and Artist. Genres are
    /// normalized lowercase, matching scanner output.
    async fn add_track(&self, title: &str, genres: &[&str]) -> i64 {
        let artist_id = sqlx::query("INSERT INTO artists (name) VALUES (?)")
            .bind(format!("{title} Artist"))
            .execute(&self.pool)
            .await
            .unwrap()
            .last_insert_rowid();
        let album_id = sqlx::query("INSERT INTO albums (title, album_artist_id) VALUES (?, ?)")
            .bind(format!("{title} Album"))
            .bind(artist_id)
            .execute(&self.pool)
            .await
            .unwrap()
            .last_insert_rowid();
        let track_id = sqlx::query(
            "INSERT INTO tracks (\
                preferred_media_file_id, normalized_identity_key, title, album_id, \
                disc_number, track_number, year, genre, duration_ms\
             ) VALUES (NULL, ?, ?, ?, 1, 1, 2026, NULL, 180000)",
        )
        .bind(format!("v1|{title}"))
        .bind(title)
        .bind(album_id)
        .execute(&self.pool)
        .await
        .unwrap()
        .last_insert_rowid();
        let media_file_id = sqlx::query(
            "INSERT INTO media_files (\
                track_id, path, file_size, modified_ns, fidelity_rank, genres_version, identifier_version\
             ) VALUES (?, ?, 1, 1, 1, 1, 1)",
        )
        .bind(track_id)
        .bind(format!("{title}.flac"))
        .execute(&self.pool)
        .await
        .unwrap()
        .last_insert_rowid();
        sqlx::query("UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?")
            .bind(media_file_id)
            .bind(track_id)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)")
            .bind(track_id)
            .bind(artist_id)
            .execute(&self.pool)
            .await
            .unwrap();
        for genre in genres {
            sqlx::query(
                "INSERT INTO track_genres (track_id, normalized_value, source) VALUES (?, ?, 'test')",
            )
            .bind(track_id)
            .bind(genre.to_lowercase())
            .execute(&self.pool)
            .await
            .unwrap();
        }
        track_id
    }

    async fn prepare(&self, weights: &MixWeights, candidate_limit: usize, token: &str) {
        up_next::mark_scan_started(&self.pool, token).await.unwrap();
        up_next::process_after_scan(
            &self.pool,
            weights,
            &up_next::UpNextOptions {
                batch_size: 2,
                candidate_limit,
                ..Default::default()
            },
            token,
        )
        .await
        .unwrap();
        let status = up_next::status(&self.pool, self.host_id, weights)
            .await
            .unwrap();
        assert_eq!(status.state, "completed", "{:?}", status.failure_message);
    }

    async fn prepared(&self, weights: &MixWeights, anchor: i64) -> PreparedUpNext {
        up_next::get_prepared_up_next(&self.pool, self.host_id, anchor, weights)
            .await
            .unwrap()
            .unwrap()
    }

    async fn local(&self, weights: &MixWeights, anchor: i64) -> LocalRecommendationResponse {
        local_recommendations(
            &self.pool,
            self.host_id,
            weights,
            RecommendationSelection::Track(anchor),
            anchor,
            &[],
            None,
        )
        .await
        .unwrap()
    }

    /// Record one real Full Listen through the playback code path so ranking
    /// input revisions advance exactly as in production.
    async fn record_listen(&self, track_id: i64, session: &str, playback: &str, crossed_at: &str) {
        let duration_ms =
            sqlx::query_scalar::<_, i64>("SELECT duration_ms FROM tracks WHERE id = ?")
                .bind(track_id)
                .fetch_one(&self.pool)
                .await
                .unwrap();
        let full_listen: FullListenRequest = serde_json::from_value(serde_json::json!({
            "session": {
                "selection": { "kind": "track", "id": track_id },
                "starting_track_id": track_id,
                "starting_track_playback_id": playback,
                "started_at": crossed_at
            },
            "track_id": track_id,
            "duration_ms": duration_ms,
            "listened_ms": duration_ms,
            "position_ms": duration_ms,
            "crossed_at": crossed_at
        }))
        .unwrap();
        my_buddy_matt::playback::record_full_listen(
            &self.pool,
            self.host_id,
            session,
            playback,
            full_listen,
        )
        .await
        .unwrap();
    }
}

/// Default genre/history weights with sonic and diversity disabled, so
/// stateless recommendation scores equal their base scores exactly.
fn test_weights() -> MixWeights {
    MixWeights {
        sonic: 0.0,
        diversity: 0.0,
        ..Default::default()
    }
}

fn ids(tracks: &[PlayableTrack]) -> Vec<i64> {
    tracks.iter().map(|track| track.id).collect()
}

fn assert_score(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 0.000_001,
        "{actual} != {expected}"
    );
}

fn request_for(prepared: &PreparedUpNext, excluded: Vec<i64>) -> RefillRequest {
    assert!(!excluded.is_empty());
    let queue_index = excluded.len() as i64 - 1;
    RefillRequest {
        anchor_track_id: prepared.anchor_track_id,
        run_id: prepared.refill_run_id.unwrap(),
        after_position: prepared.refill_after_position.unwrap(),
        exclude_track_ids: excluded,
        queue_index,
        final_track_playback_id: "final-playback".to_string(),
    }
}

async fn stored_candidate_ids(pool: &SqlitePool, anchor: i64) -> Vec<i64> {
    sqlx::query_as::<_, (i64,)>(
        "SELECT candidate_track_id FROM up_next_candidates \
         WHERE user_id = (SELECT id FROM users WHERE role = 'host') \
           AND anchor_track_id = ? ORDER BY position",
    )
    .bind(anchor)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(|row| row.0)
    .collect()
}

#[tokio::test]
async fn prepared_up_next_prefers_anchor_genres_over_global_scores() {
    let fixture = Fixture::new().await;
    // Insertion order defines Track IDs and therefore tie-breaks.
    let los = fixture.add_track("Los", &["rock"]).await;
    let rock_low = fixture.add_track("Rock Low", &["rock"]).await;
    let rock_lower = fixture.add_track("Rock Lower", &["rock"]).await;
    let black_star = fixture.add_track("Black Star", &["pop"]).await;
    let pop_heard_a = fixture.add_track("Pop Heard A", &["pop"]).await;
    let pop_heard_b = fixture.add_track("Pop Heard B", &["pop"]).await;
    let rock_heard = fixture.add_track("Rock Heard", &["rock"]).await;
    let weights = test_weights();

    // Pop-dominant history: pop = 1.0, rock = 0.5 in the normalized profile.
    fixture
        .record_listen(
            pop_heard_a,
            "listen-a",
            "playback-a",
            "2026-12-28T09:00:00Z",
        )
        .await;
    fixture
        .record_listen(
            pop_heard_b,
            "listen-b",
            "playback-b",
            "2026-12-28T09:05:00Z",
        )
        .await;
    fixture
        .record_listen(rock_heard, "listen-c", "playback-c", "2026-12-28T09:10:00Z")
        .await;
    fixture.prepare(&weights, 3, "prepare-core").await;

    // Global ordering still favors pop: the unplayed pop Track outranks every
    // unplayed rock Track, so the v2 global prefix led with pop.
    let positions = sqlx::query_as::<_, (i64, i64)>(
        "SELECT track_id, position FROM up_next_base_order \
         WHERE run_id = (SELECT current_run_id FROM up_next_state WHERE id = 1)",
    )
    .fetch_all(&fixture.pool)
    .await
    .unwrap()
    .into_iter()
    .collect::<std::collections::HashMap<_, _>>();
    assert!(
        positions[&black_star] < positions[&rock_low],
        "the unplayed pop Track must outrank unplayed rock globally"
    );

    let prepared = fixture.prepared(&weights, los).await;
    assert_eq!(prepared.status, "ready");
    assert_eq!(
        ids(&prepared.candidates),
        vec![rock_heard, rock_low, rock_lower],
        "genuine rock matches lead, ordered by base score then Track ID"
    );
    assert!(
        !ids(&prepared.candidates).contains(&black_star),
        "the unrelated global leader is not in the genuine-match list"
    );

    // Unplayed Tracks receive no history credit: rock = 0.45 * 0.5 and the
    // global pop leader = 0.45 * 1.0 exactly (the old formula added 0.105).
    let scores = prepared
        .candidates
        .iter()
        .map(|track| (track.id, track.score))
        .collect::<std::collections::HashMap<_, _>>();
    assert_score(scores[&rock_low], 0.225);
    assert_score(scores[&rock_lower], 0.225);
    assert!(
        scores[&rock_heard] > 0.225,
        "a played Track keeps its count and recency components"
    );
    let black_star_base = sqlx::query_scalar::<_, f64>(
        "SELECT base_score FROM up_next_base_scores \
         WHERE run_id = (SELECT current_run_id FROM up_next_state WHERE id = 1) \
           AND track_id = ?",
    )
    .bind(black_star)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_score(black_star_base, 0.45);
    fixture.pool.close().await;
}

#[tokio::test]
async fn unplayed_tracks_get_zero_history_on_the_stateless_seam() {
    let fixture = Fixture::new().await;
    let anchor = fixture.add_track("Anchor", &["rock"]).await;
    let unplayed_pop = fixture.add_track("Unplayed Pop", &["pop"]).await;
    let played_pop = fixture.add_track("Played Pop", &["pop"]).await;
    let weights = test_weights();
    fixture
        .record_listen(
            played_pop,
            "listen-pop",
            "playback-pop",
            "2026-12-28T09:00:00Z",
        )
        .await;
    fixture.prepare(&weights, 5, "prepare-stateless").await;

    // Stateless local recommendations: with sonic/diversity disabled the
    // score is the base score, so the unplayed Track must be exactly the
    // genre component 0.45 * 1.0 with no recency boost.
    let local = fixture.local(&weights, anchor).await;
    let scores = local
        .tracks
        .iter()
        .map(|track| (track.id, track.score))
        .collect::<std::collections::HashMap<_, _>>();
    assert_score(scores[&unplayed_pop], 0.45);
    assert!(
        scores[&played_pop] > 0.45,
        "the played Track retains its history component"
    );

    // Prepared seam agrees on the same unplayed score.
    let prepared = fixture.prepared(&weights, anchor).await;
    let prepared_scores = prepared
        .candidates
        .iter()
        .map(|track| (track.id, track.score))
        .collect::<std::collections::HashMap<_, _>>();
    assert_score(prepared_scores[&unplayed_pop], 0.45);
    assert!(prepared_scores[&played_pop] > 0.45);
    fixture.pool.close().await;
}

#[tokio::test]
async fn multi_genre_anchors_match_any_shared_genre() {
    let fixture = Fixture::new().await;
    let anchor = fixture.add_track("Anchor", &["rock", "pop"]).await;
    let rock_only = fixture.add_track("Rock Only", &["rock"]).await;
    let pop_only = fixture.add_track("Pop Only", &["pop"]).await;
    let rock_jazz = fixture.add_track("Rock Jazz", &["rock", "jazz"]).await;
    let jazz_only = fixture.add_track("Jazz Only", &["jazz"]).await;
    let weights = test_weights();
    fixture.prepare(&weights, 4, "prepare-multi").await;

    // No listens: the profile falls back to effective Library counts (rock 3,
    // pop 2, jazz 2), so rock weighs 1.0 and pop/jazz weigh 2/3. Every Track
    // sharing either anchor genre is genuine; the jazz-only Track is neutral
    // backfill and comes last.
    let prepared = fixture.prepared(&weights, anchor).await;
    assert_eq!(
        ids(&prepared.candidates),
        vec![rock_only, rock_jazz, pop_only, jazz_only],
        "any single shared normalized genre counts; backfill follows genuine matches"
    );
    let scores = prepared
        .candidates
        .iter()
        .map(|track| (track.id, track.score))
        .collect::<std::collections::HashMap<_, _>>();
    assert_score(scores[&rock_only], 0.45);
    assert_score(scores[&rock_jazz], 0.45);
    assert_score(scores[&pop_only], 0.3);
    assert_score(scores[&jazz_only], 0.3);

    // With a limit of three the neutral jazz-only Track is not needed.
    fixture.prepare(&weights, 3, "prepare-multi-short").await;
    let short = fixture.prepared(&weights, anchor).await;
    assert_eq!(ids(&short.candidates), vec![rock_only, rock_jazz, pop_only]);
    fixture.pool.close().await;
}

#[tokio::test]
async fn unknown_anchor_keeps_the_global_prefix_fallback() {
    let fixture = Fixture::new().await;
    let pop_a = fixture.add_track("Pop A", &["pop"]).await;
    let pop_b = fixture.add_track("Pop B", &["pop"]).await;
    let rock = fixture.add_track("Rock", &["rock"]).await;
    let anchor = fixture.add_track("Unknown Anchor", &[]).await;
    let weights = test_weights();
    fixture.prepare(&weights, 2, "prepare-unknown-anchor").await;

    // Library-count profile: pop = 1.0, rock = 0.5, so the global order is
    // pop A, pop B, rock, anchor. An anchor with no effective genre keeps the
    // documented global-prefix fallback.
    let prepared = fixture.prepared(&weights, anchor).await;
    assert_eq!(prepared.status, "ready");
    assert_eq!(ids(&prepared.candidates), vec![pop_a, pop_b]);
    assert!(!ids(&prepared.candidates).contains(&rock));
    fixture.pool.close().await;
}

#[tokio::test]
async fn unknown_candidates_are_neutral_backfill_only() {
    let fixture = Fixture::new().await;
    let anchor = fixture.add_track("Anchor", &["rock"]).await;
    let rock = fixture.add_track("Rock", &["rock"]).await;
    let unknown_a = fixture.add_track("Unknown A", &[]).await;
    let unknown_b = fixture.add_track("Unknown B", &[]).await;
    let weights = test_weights();
    fixture
        .prepare(&weights, 3, "prepare-unknown-candidates")
        .await;

    // Unknown Metadata is neutral: no similarity boost, no arbitrary
    // exclusion. Unknown Tracks appear only after every genuine match.
    let prepared = fixture.prepared(&weights, anchor).await;
    assert_eq!(ids(&prepared.candidates), vec![rock, unknown_a, unknown_b]);
    let scores = prepared
        .candidates
        .iter()
        .map(|track| (track.id, track.score))
        .collect::<std::collections::HashMap<_, _>>();
    assert_score(scores[&rock], 0.45);
    assert_score(scores[&unknown_a], 0.225);
    assert_score(scores[&unknown_b], 0.225);

    // When genuine matches fill the list, unknown Tracks are not needed.
    fixture.prepare(&weights, 1, "prepare-unknown-short").await;
    let short = fixture.prepared(&weights, anchor).await;
    assert_eq!(ids(&short.candidates), vec![rock]);
    fixture.pool.close().await;
}

#[tokio::test]
async fn corrected_anchor_genres_change_matching_after_reprepare() {
    let fixture = Fixture::new().await;
    let pop_a = fixture.add_track("Pop A", &["pop"]).await;
    let pop_b = fixture.add_track("Pop B", &["pop"]).await;
    let rock = fixture.add_track("Rock", &["rock"]).await;
    let anchor = fixture.add_track("Anchor", &[]).await;
    let weights = test_weights();
    fixture
        .prepare(&weights, 2, "prepare-before-correction")
        .await;

    // Unknown anchor: global fallback leads with the higher-scored pop Tracks.
    let before = fixture.prepared(&weights, anchor).await;
    assert_eq!(ids(&before.candidates), vec![pop_a, pop_b]);

    // A per-User genre correction makes the anchor effectively rock.
    store_correction(
        &fixture.pool,
        &CorrectionInput {
            track_id: anchor,
            user_id: fixture.host_id,
            field: CorrectionField::Genre,
            value_key: None,
            operation: CorrectionOperation::Set,
            source: "anchor-aware-test".to_string(),
            raw_value: "Rock".to_string(),
            idempotency_key: "anchor-genre-rock".to_string(),
            supersede: false,
        },
    )
    .await
    .unwrap();
    let stale = fixture.prepared(&weights, anchor).await;
    assert_eq!(stale.status, "stale");
    assert!(stale.candidates.is_empty());

    fixture
        .prepare(&weights, 2, "prepare-after-correction")
        .await;
    let after = fixture.prepared(&weights, anchor).await;
    assert_eq!(after.status, "ready");
    assert_eq!(
        ids(&after.candidates),
        vec![rock, pop_a],
        "Effective Metadata drives matching: the rock Track is now a genuine \
         match and leads; pop continues only as neutral backfill"
    );
    fixture.pool.close().await;
}

#[tokio::test]
async fn feedback_exclusions_remove_genuine_matches() {
    let fixture = Fixture::new().await;
    let anchor = fixture.add_track("Anchor", &["rock"]).await;
    let excluded_rock = fixture.add_track("Excluded Rock", &["rock"]).await;
    let other_rock = fixture.add_track("Other Rock", &["rock"]).await;
    let pop = fixture.add_track("Pop", &["pop"]).await;
    let weights = test_weights();
    fixture
        .prepare(&weights, 3, "prepare-before-feedback")
        .await;
    let before = fixture.prepared(&weights, anchor).await;
    assert!(ids(&before.candidates).contains(&excluded_rock));

    set_track_feedback(
        &fixture.pool,
        &MixCache::new(),
        fixture.host_id,
        excluded_rock,
        FeedbackSignal::Dislike,
        Some("test:anchor-aware"),
        None,
    )
    .await
    .unwrap();
    fixture.prepare(&weights, 3, "prepare-after-feedback").await;
    let after = fixture.prepared(&weights, anchor).await;
    assert_eq!(
        ids(&after.candidates),
        vec![other_rock, pop],
        "explicit feedback exclusions apply to genuine matches and backfill alike"
    );
    fixture.pool.close().await;
}

#[tokio::test]
async fn refill_appends_the_total_order_without_duplicates_or_reordering() {
    let fixture = Fixture::new().await;
    let anchor = fixture.add_track("Anchor", &["rock"]).await;
    let rock_a = fixture.add_track("Rock A", &["rock"]).await;
    let rock_b = fixture.add_track("Rock B", &["rock"]).await;
    let pop_a = fixture.add_track("Pop A", &["pop"]).await;
    let pop_b = fixture.add_track("Pop B", &["pop"]).await;
    let weights = test_weights();
    fixture.prepare(&weights, 2, "prepare-refill").await;

    // Genuine rock matches fill the initial list; pop continues as backfill.
    let initial = fixture.prepared(&weights, anchor).await;
    assert_eq!(ids(&initial.candidates), vec![rock_a, rock_b]);
    assert_eq!(initial.refill_after_position, Some(1));

    let mut session_tracks = vec![anchor];
    session_tracks.extend(ids(&initial.candidates));
    let request = request_for(&initial, session_tracks.clone());
    let first = prepare_refill(
        &fixture.pool,
        fixture.host_id,
        "session-a",
        request.clone(),
        &weights,
    )
    .await
    .unwrap();
    assert_eq!(
        ids(&first.candidates),
        vec![pop_a, pop_b],
        "refill continues with neutral backfill after genuine matches"
    );
    assert_eq!(first.prepared_count, 2);
    assert_eq!(first.reused_count, 0);
    assert_eq!(first.next_position, 3);
    assert!(first.exhausted);
    assert_eq!(
        stored_candidate_ids(&fixture.pool, anchor).await,
        vec![rock_a, rock_b, pop_a, pop_b],
        "appends preserve the existing order and add no duplicates"
    );

    // An identical retry is idempotent and returns the same rows.
    let retry = prepare_refill(
        &fixture.pool,
        fixture.host_id,
        "session-a",
        request.clone(),
        &weights,
    )
    .await
    .unwrap();
    assert_eq!(retry.prepared_count, 0);
    assert_eq!(retry.reused_count, 2);
    assert_eq!(ids(&retry.candidates), ids(&first.candidates));
    assert_eq!(retry.next_position, first.next_position);

    // A second Session shares the stored work and filters its own exclusions.
    let mut other_tracks = session_tracks.clone();
    other_tracks.push(pop_a);
    let other = prepare_refill(
        &fixture.pool,
        fixture.host_id,
        "session-b",
        request_for(&initial, other_tracks),
        &weights,
    )
    .await
    .unwrap();
    assert_eq!(ids(&other.candidates), vec![pop_b]);
    assert_eq!(other.prepared_count, 0);

    // A cursor that does not belong to the list is rejected.
    let bogus = RefillRequest {
        after_position: 99,
        ..request_for(&initial, session_tracks)
    };
    let error = prepare_refill(&fixture.pool, fixture.host_id, "session-c", bogus, &weights)
        .await
        .unwrap_err();
    assert!(matches!(error, RefillError::BadRequest(_)));
    fixture.pool.close().await;
}

#[tokio::test]
async fn short_lists_and_empty_refills_stay_bounded() {
    let fixture = Fixture::new().await;
    let anchor = fixture.add_track("Anchor", &["rock"]).await;
    let rock = fixture.add_track("Rock", &["rock"]).await;
    let weights = test_weights();
    fixture.prepare(&weights, 5, "prepare-short").await;

    // Fewer eligible Tracks than the candidate limit: the list is short and
    // its single exhaustion refill is empty and idempotent.
    let initial = fixture.prepared(&weights, anchor).await;
    assert_eq!(ids(&initial.candidates), vec![rock]);
    assert_eq!(initial.refill_after_position, Some(0));
    let request = request_for(&initial, vec![anchor, rock]);
    let first = prepare_refill(
        &fixture.pool,
        fixture.host_id,
        "short-session",
        request.clone(),
        &weights,
    )
    .await
    .unwrap();
    assert!(first.candidates.is_empty());
    assert!(first.exhausted);
    assert_eq!(first.next_position, 0);
    assert_eq!(first.prepared_count, 0);
    let retry = prepare_refill(
        &fixture.pool,
        fixture.host_id,
        "short-session",
        request,
        &weights,
    )
    .await
    .unwrap();
    assert!(retry.candidates.is_empty());
    assert_eq!(retry.prepared_count, 0);
    fixture.pool.close().await;
}

#[tokio::test]
async fn reprepare_preserves_suffix_only_against_the_anchor_total_order() {
    let fixture = Fixture::new().await;
    let anchor = fixture.add_track("Anchor", &["rock"]).await;
    let rock = fixture.add_track("Rock", &["rock"]).await;
    let pop_a = fixture.add_track("Pop A", &["pop"]).await;
    let pop_b = fixture.add_track("Pop B", &["pop"]).await;
    let pop_c = fixture.add_track("Pop C", &["pop"]).await;
    let weights = test_weights();
    fixture.prepare(&weights, 1, "prepare-suffix-a").await;

    // Library-count profile: pop 3 vs rock 2, so pop outscores rock globally
    // (0.45 vs 0.3). The anchor's total order nevertheless leads with the
    // genuine rock match, then backfills pop in global order.
    let initial = fixture.prepared(&weights, anchor).await;
    assert_eq!(ids(&initial.candidates), vec![rock]);
    let request = request_for(&initial, vec![anchor, rock]);
    let refill = prepare_refill(
        &fixture.pool,
        fixture.host_id,
        "suffix-session",
        request,
        &weights,
    )
    .await
    .unwrap();
    assert_eq!(ids(&refill.candidates), vec![pop_a]);
    assert_eq!(refill.next_position, 1);

    // A title correction forces a new run without changing any score or
    // genre, so the new total order is identical and the suffix must survive.
    store_correction(
        &fixture.pool,
        &CorrectionInput {
            track_id: pop_b,
            user_id: fixture.host_id,
            field: CorrectionField::Title,
            value_key: None,
            operation: CorrectionOperation::Set,
            source: "anchor-aware-test".to_string(),
            raw_value: "Pop B Renamed".to_string(),
            idempotency_key: "suffix-title-correction".to_string(),
            supersede: false,
        },
    )
    .await
    .unwrap();
    fixture.prepare(&weights, 1, "prepare-suffix-b").await;

    let after = fixture.prepared(&weights, anchor).await;
    assert_eq!(after.status, "ready");
    assert_ne!(after.refill_run_id, initial.refill_run_id);
    let rows = sqlx::query_as::<_, (i64, i64, f64)>(
        "SELECT position, candidate_track_id, score FROM up_next_candidates \
         WHERE user_id = (SELECT id FROM users WHERE role = 'host') \
           AND anchor_track_id = ? ORDER BY position",
    )
    .bind(anchor)
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        rows.len(),
        2,
        "the validated suffix survives reprepare; global-order validation \
         would delete it because pop outranks rock globally"
    );
    assert_eq!(rows[0].0, 0);
    assert_eq!(rows[0].1, rock);
    assert_eq!(rows[1].0, 1);
    assert_eq!(rows[1].1, pop_a);
    assert_eq!(ids(&after.candidates), vec![rock, pop_a]);
    assert_eq!(after.refill_after_position, Some(1));
    let _ = pop_c;
    fixture.pool.close().await;
}

#[tokio::test]
async fn unchanged_restart_reuses_the_anchor_aware_run_byte_for_byte() {
    let fixture = Fixture::new().await;
    let anchor = fixture.add_track("Anchor", &["rock"]).await;
    let rock = fixture.add_track("Rock", &["rock"]).await;
    let pop = fixture.add_track("Pop", &["pop"]).await;
    let weights = test_weights();
    fixture.prepare(&weights, 2, "prepare-restart-a").await;
    let before = serde_json::to_value(fixture.prepared(&weights, anchor).await).unwrap();
    let run_before =
        sqlx::query_scalar::<_, i64>("SELECT current_run_id FROM up_next_state WHERE id = 1")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    let candidates_before = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM up_next_candidates")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    let genres_before = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM up_next_track_genres")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert!(genres_before > 0);
    fixture.pool.close().await;

    // Keep the original TempDir alive while reopening the same data directory.
    let Fixture {
        _temp,
        data_dir,
        host_id,
        ..
    } = fixture;
    let pool = db::open(&data_dir).await.unwrap();
    let fixture = Fixture {
        _temp,
        data_dir,
        pool,
        host_id,
    };
    fixture.prepare(&weights, 2, "prepare-restart-b").await;
    let after = serde_json::to_value(fixture.prepared(&weights, anchor).await).unwrap();
    assert_eq!(
        after, before,
        "unchanged inputs reuse the run byte-for-byte"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT current_run_id FROM up_next_state WHERE id = 1")
            .fetch_one(&fixture.pool)
            .await
            .unwrap(),
        run_before
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM up_next_candidates")
            .fetch_one(&fixture.pool)
            .await
            .unwrap(),
        candidates_before
    );
    assert_eq!(
        ids(&fixture.prepared(&weights, anchor).await.candidates),
        vec![rock, pop]
    );
    fixture.pool.close().await;
}
