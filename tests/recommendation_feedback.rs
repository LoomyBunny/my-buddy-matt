use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use my_buddy_matt::feedback::{
    ARTIST_LIKE_BOOST_PER_TRACK, DIRECT_LIKE_BOOST, FEEDBACK_RANKER_VERSION,
    FEEDBACK_SCHEMA_VERSION, FeedbackProfile, FeedbackRequest, FeedbackSignal,
    GENRE_LIKE_BOOST_PER_TRACK, apply_request, artist_feedback, load_profile,
    retract_artist_feedback, retract_track_feedback, set_artist_exclusion, set_track_feedback,
    track_feedback,
};
use my_buddy_matt::metadata_coverage::corrections::{
    CorrectionField, CorrectionInput, CorrectionOperation, store_correction,
};
use my_buddy_matt::mixes::{
    LocalRecommendationResponse, MixCache, MixCandidate, MixKind, MixWeights,
    RecommendationSelection, SummaryWeights, daily_candidates, local_recommendations,
    save_candidate_for_playback,
};
use my_buddy_matt::musicbrainz::{
    MusicBrainzService, MusicBrainzTransport, SystemClock, TransportRequest, TransportResponse,
    USER_AGENT,
};
use my_buddy_matt::routes::{AppState, DailyArtistsCache};
use my_buddy_matt::{db, library, scan_lifecycle, up_next};
use serde_json::{Value, json};
use sqlx::{Row as _, SqlitePool};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Copy, Debug)]
struct TrackFixture {
    id: i64,
    artist_id: i64,
}

struct Fixture {
    _temp: TempDir,
    data_dir: PathBuf,
    music_dir: PathBuf,
    pool: SqlitePool,
    cache: MixCache,
    host_id: i64,
    member_id: i64,
    anchor: TrackFixture,
    target: TrackFixture,
    artist_match: TrackFixture,
    genre_match: TrackFixture,
    other: TrackFixture,
    fallback: TrackFixture,
    fallback_match: TrackFixture,
}

async fn add_track(
    pool: &SqlitePool,
    title: &str,
    artist: &str,
    genre: Option<&str>,
    credited: bool,
) -> TrackFixture {
    let artist_id = sqlx::query_scalar::<_, i64>("SELECT id FROM artists WHERE name = ?")
        .bind(artist)
        .fetch_optional(pool)
        .await
        .unwrap();
    let artist_id = match artist_id {
        Some(id) => id,
        None => sqlx::query("INSERT INTO artists (name) VALUES (?)")
            .bind(artist)
            .execute(pool)
            .await
            .unwrap()
            .last_insert_rowid(),
    };
    let album_id = sqlx::query("INSERT INTO albums (title, album_artist_id) VALUES (?, ?)")
        .bind(format!("{title} Album"))
        .bind(artist_id)
        .execute(pool)
        .await
        .unwrap()
        .last_insert_rowid();
    let track_id = sqlx::query(
        "INSERT INTO tracks (\
            preferred_media_file_id, normalized_identity_key, title, album_id, \
            disc_number, track_number, year, genre, duration_ms\
         ) VALUES (NULL, ?, ?, ?, 1, 1, 2026, ?, 180000)",
    )
    .bind(format!("v1|{title}"))
    .bind(title)
    .bind(album_id)
    .bind(genre)
    .execute(pool)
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
    .execute(pool)
    .await
    .unwrap()
    .last_insert_rowid();
    sqlx::query("UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?")
        .bind(media_file_id)
        .bind(track_id)
        .execute(pool)
        .await
        .unwrap();
    if credited {
        sqlx::query("INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)")
            .bind(track_id)
            .bind(artist_id)
            .execute(pool)
            .await
            .unwrap();
    }
    if let Some(genre) = genre {
        sqlx::query(
            "INSERT INTO track_genres (track_id, normalized_value, source) VALUES (?, ?, 'test')",
        )
        .bind(track_id)
        .bind(genre.to_lowercase())
        .execute(pool)
        .await
        .unwrap();
    }
    TrackFixture {
        id: track_id,
        artist_id,
    }
}

impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let music_dir = temp.path().join("music");
        std::fs::create_dir_all(&music_dir).unwrap();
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
        let anchor = add_track(&pool, "Anchor", "Anchor Artist", Some("ambient"), true).await;
        let target = add_track(&pool, "Target", "Target Artist", Some("jazz"), true).await;
        let artist_match = add_track(
            &pool,
            "Artist Match",
            "Target Artist",
            Some("classical"),
            true,
        )
        .await;
        let genre_match = add_track(&pool, "Genre Match", "Genre Artist", Some("jazz"), true).await;
        let other = add_track(&pool, "Other", "Other Artist", Some("rock"), true).await;
        let fallback = add_track(&pool, "Fallback", "Fallback Artist", None, false).await;
        let fallback_match =
            add_track(&pool, "Fallback Match", "Fallback Artist", None, false).await;
        Self {
            _temp: temp,
            data_dir,
            music_dir,
            pool,
            cache: MixCache::new(),
            host_id,
            member_id,
            anchor,
            target,
            artist_match,
            genre_match,
            other,
            fallback,
            fallback_match,
        }
    }
}

fn zero_weights() -> MixWeights {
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
) -> LocalRecommendationResponse {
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
}

async fn daily(
    pool: &SqlitePool,
    cache: &MixCache,
    user_id: i64,
    weights: &MixWeights,
) -> Vec<MixCandidate> {
    daily_candidates(pool, cache, user_id, weights, true, false)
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

fn scores(response: &LocalRecommendationResponse) -> BTreeMap<i64, f64> {
    response
        .tracks
        .iter()
        .map(|track| (track.id, track.score))
        .collect()
}

fn assert_score(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 0.000_001,
        "{actual} != {expected}"
    );
}

fn mix_signature(candidates: &[MixCandidate]) -> Vec<(String, Vec<(i64, String)>)> {
    candidates
        .iter()
        .map(|candidate| {
            (
                candidate.kind.as_str().to_string(),
                candidate
                    .tracks
                    .iter()
                    .map(|track| (track.id, track.score_display.clone()))
                    .collect(),
            )
        })
        .collect()
}

async fn revision(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT input_revision FROM up_next_state WHERE id = 1")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn current_run(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT current_run_id FROM up_next_state WHERE id = 1")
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

#[tokio::test]
async fn persistence_changes_and_retraction_are_idempotent() {
    let fixture = Fixture::new().await;
    let first = set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
        FeedbackSignal::Like,
        Some("track:target"),
        Some(fixture.target.id),
    )
    .await
    .unwrap();
    assert!(first.changed);
    let record = first.feedback.unwrap();
    assert_eq!(record.user_id, fixture.host_id);
    assert_eq!(record.track_id, Some(fixture.target.id));
    assert_eq!(record.anchor_track_id, Some(fixture.target.id));
    assert_eq!(record.context, "track:target");
    assert_eq!(record.schema_version, FEEDBACK_SCHEMA_VERSION);
    assert_eq!(record.ranker_version, FEEDBACK_RANKER_VERSION);
    assert!(!record.created_at.is_empty() && !record.updated_at.is_empty());
    let first_revision = revision(&fixture.pool).await;

    let retry = set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
        FeedbackSignal::Like,
        Some("track:target"),
        Some(fixture.target.id),
    )
    .await
    .unwrap();
    assert!(!retry.changed);
    assert_eq!(retry.feedback.unwrap(), record);
    assert_eq!(revision(&fixture.pool).await, first_revision);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM recommendation_feedback")
            .fetch_one(&fixture.pool)
            .await
            .unwrap(),
        1
    );

    let changed = set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
        FeedbackSignal::Dislike,
        Some("mix:changed"),
        Some(fixture.anchor.id),
    )
    .await
    .unwrap();
    assert!(changed.changed);
    let changed = changed.feedback.unwrap();
    assert_eq!(changed.id, record.id);
    assert_eq!(changed.created_at, record.created_at);
    assert_eq!(changed.signal, "dislike");
    assert_eq!(changed.context, "mix:changed");
    assert_eq!(changed.anchor_track_id, Some(fixture.anchor.id));
    assert!(revision(&fixture.pool).await > first_revision);
    let changed_revision = revision(&fixture.pool).await;

    let retracted = retract_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
    )
    .await
    .unwrap();
    assert!(retracted.changed);
    assert!(retracted.feedback.is_none());
    assert!(
        track_feedback(&fixture.pool, fixture.host_id, fixture.target.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(revision(&fixture.pool).await > changed_revision);
    let retracted_revision = revision(&fixture.pool).await;
    let repeated = retract_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
    )
    .await
    .unwrap();
    assert!(!repeated.changed);
    assert_eq!(revision(&fixture.pool).await, retracted_revision);
}

#[tokio::test]
async fn feedback_is_isolated_per_user_and_cache_and_prepared_run_are_user_scoped() {
    let fixture = Fixture::new().await;
    let weights = zero_weights();
    let host_before = local(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    let host_mix_before = daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights).await;
    prepare(&fixture.pool, &weights, "user-isolation-host").await;
    let prepared_run = current_run(&fixture.pool).await;
    let prepared_revision = revision(&fixture.pool).await;
    let prepared_before =
        prepared(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;

    set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.member_id,
        fixture.target.id,
        FeedbackSignal::Dislike,
        Some("member:test"),
        None,
    )
    .await
    .unwrap();
    assert!(
        track_feedback(&fixture.pool, fixture.host_id, fixture.target.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        track_feedback(&fixture.pool, fixture.member_id, fixture.target.id)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(revision(&fixture.pool).await, prepared_revision);
    assert_eq!(current_run(&fixture.pool).await, prepared_run);
    let prepared_after =
        prepared(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert_eq!(prepared_after.status, "ready");
    assert_eq!(
        ids(&prepared_after.candidates),
        ids(&prepared_before.candidates)
    );

    let member_after = local(
        &fixture.pool,
        fixture.member_id,
        fixture.anchor.id,
        &weights,
    )
    .await;
    assert!(!ids(&member_after.tracks).contains(&fixture.target.id));
    let host_after = local(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert_eq!(ids(&host_after.tracks), ids(&host_before.tracks));
    assert_eq!(scores(&host_after), scores(&host_before));

    let member_mix = daily(&fixture.pool, &fixture.cache, fixture.member_id, &weights).await;
    assert!(member_mix.iter().all(|candidate| {
        candidate
            .tracks
            .iter()
            .all(|track| track.id != fixture.target.id)
    }));
    let host_mix_after = daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights).await;
    assert_eq!(
        mix_signature(&host_mix_after),
        mix_signature(&host_mix_before)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_users_do_not_evict_or_return_each_others_mix_cache_entries() {
    let fixture = Fixture::new().await;
    let weights = zero_weights();
    set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.member_id,
        fixture.target.id,
        FeedbackSignal::Dislike,
        Some("member:concurrent"),
        None,
    )
    .await
    .unwrap();

    let (host, member) = tokio::join!(
        daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights),
        daily(&fixture.pool, &fixture.cache, fixture.member_id, &weights)
    );
    assert_eq!(host.len(), MixKind::ALL.len());
    assert_eq!(member.len(), MixKind::ALL.len());
    assert!(mix_ids(discovery(&host)).contains(&fixture.target.id));
    assert!(!mix_ids(discovery(&member)).contains(&fixture.target.id));
    let host_keys = host
        .iter()
        .map(|candidate| candidate.generation_key.clone())
        .collect::<Vec<_>>();
    let member_keys = member
        .iter()
        .map(|candidate| candidate.generation_key.clone())
        .collect::<Vec<_>>();

    let (host_cached, member_cached) = tokio::join!(
        daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights),
        daily(&fixture.pool, &fixture.cache, fixture.member_id, &weights)
    );
    assert_eq!(
        host_cached
            .iter()
            .map(|candidate| candidate.generation_key.clone())
            .collect::<Vec<_>>(),
        host_keys
    );
    assert_eq!(
        member_cached
            .iter()
            .map(|candidate| candidate.generation_key.clone())
            .collect::<Vec<_>>(),
        member_keys
    );
}

#[tokio::test]
async fn negative_track_feedback_excludes_every_mix_pool_and_local_candidates() {
    let fixture = Fixture::new().await;
    let weights = zero_weights();
    assert!(
        mix_ids(discovery(
            &daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights).await
        ))
        .contains(&fixture.target.id)
    );

    set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
        FeedbackSignal::NotInterested,
        Some("test:negative"),
        None,
    )
    .await
    .unwrap();
    let after = local(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert!(!ids(&after.tracks).contains(&fixture.target.id));
    let candidates = daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights).await;
    assert!(candidates.iter().all(|candidate| {
        candidate
            .tracks
            .iter()
            .all(|track| track.id != fixture.target.id)
    }));

    // Dislike and Not interested have identical ranking semantics and thus the
    // same profile fingerprint. A real signal change must still invalidate the
    // entry rather than allowing the cleared map to become an empty cache hit.
    let previous_keys = candidates
        .iter()
        .map(|candidate| candidate.generation_key.clone())
        .collect::<Vec<_>>();
    set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
        FeedbackSignal::Dislike,
        Some("test:negative"),
        None,
    )
    .await
    .unwrap();
    let changed_signal = daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights).await;
    assert_eq!(changed_signal.len(), MixKind::ALL.len());
    assert!(changed_signal.iter().all(|candidate| {
        candidate
            .tracks
            .iter()
            .all(|track| track.id != fixture.target.id)
    }));
    assert_ne!(
        changed_signal
            .iter()
            .map(|candidate| candidate.generation_key.clone())
            .collect::<Vec<_>>(),
        previous_keys
    );

    retract_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
    )
    .await
    .unwrap();
    let restored = local(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert!(ids(&restored.tracks).contains(&fixture.target.id));
}

#[tokio::test]
async fn artist_exclusion_covers_credits_and_album_artist_fallback() {
    let fixture = Fixture::new().await;
    let weights = zero_weights();
    let first = set_artist_exclusion(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.artist_id,
        Some(fixture.target.id),
        Some("test:artist"),
        Some(fixture.target.id),
    )
    .await
    .unwrap();
    assert!(first.changed);
    let record = first.feedback.unwrap();
    assert_eq!(record.artist_id, Some(fixture.target.artist_id));
    assert_eq!(record.source_track_id, Some(fixture.target.id));
    let artist_revision = revision(&fixture.pool).await;
    let retry = set_artist_exclusion(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.artist_id,
        Some(fixture.target.id),
        Some("test:artist"),
        Some(fixture.target.id),
    )
    .await
    .unwrap();
    assert!(!retry.changed);
    assert_eq!(revision(&fixture.pool).await, artist_revision);

    // Source-only forms resolve the primary credited Artist server-side.
    let fallback_request = FeedbackRequest {
        track_id: None,
        artist_id: None,
        source_track_id: Some(fixture.fallback.id),
        anchor_track_id: Some(fixture.fallback.id),
        context: Some("test:fallback".into()),
        signal: "exclude_artist".into(),
        return_to: None,
        fragment: None,
        view_track_id: None,
        view_context: None,
    };
    apply_request(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        &fallback_request,
    )
    .await
    .unwrap();
    assert_eq!(
        artist_feedback(&fixture.pool, fixture.host_id, fixture.fallback.artist_id)
            .await
            .unwrap()
            .unwrap()
            .artist_id,
        Some(fixture.fallback.artist_id)
    );

    let after = local(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    let remaining = ids(&after.tracks);
    for excluded in [
        fixture.target.id,
        fixture.artist_match.id,
        fixture.fallback.id,
        fixture.fallback_match.id,
    ] {
        assert!(
            !remaining.contains(&excluded),
            "Track {excluded} was not excluded"
        );
    }
    assert!(remaining.contains(&fixture.genre_match.id));
    let candidates = daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights).await;
    assert!(candidates.iter().all(|candidate| {
        candidate.tracks.iter().all(|track| {
            ![
                fixture.target.id,
                fixture.artist_match.id,
                fixture.fallback.id,
                fixture.fallback_match.id,
            ]
            .contains(&track.id)
        })
    }));

    prepare(&fixture.pool, &weights, "artist-exclusion").await;
    let prepared = prepared(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    let prepared_ids = ids(&prepared.candidates);
    assert!(!prepared_ids.contains(&fixture.target.id));
    assert!(!prepared_ids.contains(&fixture.artist_match.id));
    assert!(!prepared_ids.contains(&fixture.fallback.id));
    assert!(!prepared_ids.contains(&fixture.fallback_match.id));
    assert!(prepared_ids.contains(&fixture.other.id));

    retract_artist_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.artist_id,
    )
    .await
    .unwrap();
    let restored = local(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert!(ids(&restored.tracks).contains(&fixture.target.id));
    assert!(ids(&restored.tracks).contains(&fixture.artist_match.id));
}

#[tokio::test]
async fn source_only_artist_resolution_matches_display_order_for_tied_positions() {
    let fixture = Fixture::new().await;
    let weights = zero_weights();
    let aardvark_id = sqlx::query("INSERT INTO artists (name) VALUES ('Aardvark')")
        .execute(&fixture.pool)
        .await
        .unwrap()
        .last_insert_rowid();
    sqlx::query("INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)")
        .bind(fixture.target.id)
        .bind(aardvark_id)
        .execute(&fixture.pool)
        .await
        .unwrap();

    let candidates = daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights).await;
    let target = discovery(&candidates)
        .tracks
        .iter()
        .find(|track| track.id == fixture.target.id)
        .unwrap();
    assert_eq!(target.primary_artist_id(), Some(aardvark_id));

    let request = FeedbackRequest {
        track_id: None,
        artist_id: None,
        source_track_id: Some(fixture.target.id),
        anchor_track_id: Some(fixture.target.id),
        context: Some("test:tied-credits".into()),
        signal: "exclude_artist".into(),
        return_to: None,
        fragment: None,
        view_track_id: None,
        view_context: None,
    };
    apply_request(&fixture.pool, &fixture.cache, fixture.host_id, &request)
        .await
        .unwrap();
    assert!(
        artist_feedback(&fixture.pool, fixture.host_id, aardvark_id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        artist_feedback(&fixture.pool, fixture.host_id, fixture.target.artist_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn positive_feedback_has_interpretable_ranking_effects_and_invalidates_mix_cache() {
    let fixture = Fixture::new().await;
    let weights = zero_weights();
    let before = daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights).await;
    let stale_generation_key = discovery(&before).generation_key.clone();
    assert!(
        !discovery(&before)
            .selection_inputs_json
            .contains("feedback")
    );
    let local_before = local(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert!(local_before.tracks.iter().all(|track| track.score == 0.0));

    let first_revision = revision(&fixture.pool).await;
    set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
        FeedbackSignal::Like,
        Some("test:positive"),
        Some(fixture.target.id),
    )
    .await
    .unwrap();
    assert!(revision(&fixture.pool).await > first_revision);

    let after = daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights).await;
    let discovery = discovery(&after);
    assert_ne!(discovery.generation_key, stale_generation_key);
    assert_eq!(mix_ids(discovery)[0], fixture.target.id);
    assert_eq!(mix_ids(discovery)[1], fixture.artist_match.id);
    assert_eq!(mix_ids(discovery)[2], fixture.genre_match.id);
    assert_score(discovery.tracks[0].score, DIRECT_LIKE_BOOST);
    assert_score(discovery.tracks[1].score, ARTIST_LIKE_BOOST_PER_TRACK);
    assert_score(discovery.tracks[2].score, GENRE_LIKE_BOOST_PER_TRACK);
    assert!(
        discovery
            .selection_inputs_json
            .contains(FEEDBACK_RANKER_VERSION)
    );
    assert!(discovery.selection_inputs_json.contains("fingerprint"));

    let local_after = local(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert_eq!(ids(&local_after.tracks)[0], fixture.target.id);
    let scores = scores(&local_after);
    assert_score(scores[&fixture.target.id], DIRECT_LIKE_BOOST);
    assert_score(
        scores[&fixture.artist_match.id],
        ARTIST_LIKE_BOOST_PER_TRACK,
    );
    assert_score(scores[&fixture.genre_match.id], GENRE_LIKE_BOOST_PER_TRACK);
    assert_score(scores[&fixture.other.id], 0.0);

    // A pre-feedback generation key cannot be played into a saved Mix after
    // the write, even if a caller retained it.
    assert!(
        save_candidate_for_playback(
            &fixture.pool,
            &fixture.cache,
            fixture.host_id,
            &stale_generation_key,
            fixture.target.id,
        )
        .await
        .is_err()
    );

    let cached_generation_keys = after
        .iter()
        .map(|candidate| candidate.generation_key.clone())
        .collect::<Vec<_>>();
    let cached_revision = revision(&fixture.pool).await;
    let retry = set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
        FeedbackSignal::Like,
        Some("test:positive"),
        Some(fixture.target.id),
    )
    .await
    .unwrap();
    assert!(!retry.changed);
    assert_eq!(revision(&fixture.pool).await, cached_revision);
    let cached = daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights).await;
    assert_eq!(
        cached
            .iter()
            .map(|candidate| candidate.generation_key.clone())
            .collect::<Vec<_>>(),
        cached_generation_keys
    );

    let empty = FeedbackProfile::default();
    assert_score(empty.affinity_boost(999, &[], &[]), 0.0);
    let profile = load_profile(&fixture.pool, fixture.host_id).await.unwrap();
    assert_score(profile.affinity_boost(999, &[], &[]), 0.0);
}

#[tokio::test]
async fn prepared_up_next_invalidates_reuses_and_supports_excluded_anchors() {
    let fixture = Fixture::new().await;
    let weights = zero_weights();
    prepare(&fixture.pool, &weights, "prepare-initial").await;
    let initial_run = current_run(&fixture.pool).await;
    let initial = prepared(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert_eq!(initial.status, "ready");
    assert!(ids(&initial.candidates).contains(&fixture.target.id));

    prepare(&fixture.pool, &weights, "prepare-reuse").await;
    assert_eq!(current_run(&fixture.pool).await, initial_run);
    let reused = prepared(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert_eq!(ids(&reused.candidates), ids(&initial.candidates));

    set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
        FeedbackSignal::Dislike,
        Some("test:prepared"),
        None,
    )
    .await
    .unwrap();
    let stale = prepared(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert_eq!(stale.status, "stale");
    assert!(stale.candidates.is_empty());

    prepare(&fixture.pool, &weights, "prepare-negative").await;
    let negative_run = current_run(&fixture.pool).await;
    assert_ne!(negative_run, initial_run);
    let negative = prepared(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert_eq!(negative.status, "ready");
    assert!(!ids(&negative.candidates).contains(&fixture.target.id));
    let excluded_anchor =
        prepared(&fixture.pool, fixture.host_id, fixture.target.id, &weights).await;
    assert_eq!(excluded_anchor.status, "ready");
    assert!(!excluded_anchor.candidates.is_empty());
    assert!(!ids(&excluded_anchor.candidates).contains(&fixture.target.id));

    let negative_revision = revision(&fixture.pool).await;
    let retry = set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
        FeedbackSignal::Dislike,
        Some("test:prepared"),
        None,
    )
    .await
    .unwrap();
    assert!(!retry.changed);
    assert_eq!(revision(&fixture.pool).await, negative_revision);
    prepare(&fixture.pool, &weights, "prepare-idempotent-reuse").await;
    assert_eq!(current_run(&fixture.pool).await, negative_run);

    retract_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
    )
    .await
    .unwrap();
    prepare(&fixture.pool, &weights, "prepare-restored").await;
    let restored = prepared(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert!(ids(&restored.candidates).contains(&fixture.target.id));

    set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
        FeedbackSignal::Like,
        Some("test:prepared-positive"),
        None,
    )
    .await
    .unwrap();
    prepare(&fixture.pool, &weights, "prepare-positive").await;
    let positive = prepared(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert_eq!(positive.candidates[0].id, fixture.target.id);
    assert_score(positive.candidates[0].score, DIRECT_LIKE_BOOST);
    let artist_match = positive
        .candidates
        .iter()
        .find(|track| track.id == fixture.artist_match.id)
        .unwrap();
    assert_score(artist_match.score, ARTIST_LIKE_BOOST_PER_TRACK);
}

#[tokio::test]
async fn restart_preserves_feedback_prepared_reuse_and_deterministic_ordering() {
    let mut fixture = Fixture::new().await;
    let weights = zero_weights();
    set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
        FeedbackSignal::Like,
        Some("test:restart"),
        Some(fixture.target.id),
    )
    .await
    .unwrap();
    prepare(&fixture.pool, &weights, "restart-before").await;
    let run_before = current_run(&fixture.pool).await;
    let local_before = local(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    let prepared_before =
        prepared(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    let mix_before = daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights).await;
    let record_before = track_feedback(&fixture.pool, fixture.host_id, fixture.target.id)
        .await
        .unwrap()
        .unwrap();

    fixture.pool.close().await;
    let reopened = db::open(&fixture.data_dir).await.unwrap();
    fixture.pool = reopened;
    fixture.cache = MixCache::new();

    let record_after = track_feedback(&fixture.pool, fixture.host_id, fixture.target.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record_after, record_before);
    let local_after = local(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert_eq!(ids(&local_after.tracks), ids(&local_before.tracks));
    assert_eq!(scores(&local_after), scores(&local_before));
    let repeated = local(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert_eq!(ids(&repeated.tracks), ids(&local_after.tracks));
    assert_eq!(scores(&repeated), scores(&local_after));

    prepare(&fixture.pool, &weights, "restart-after").await;
    assert_eq!(current_run(&fixture.pool).await, run_before);
    let prepared_after =
        prepared(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    assert_eq!(
        ids(&prepared_after.candidates),
        ids(&prepared_before.candidates)
    );
    assert_eq!(
        prepared_after
            .candidates
            .iter()
            .map(|track| track.score_display.clone())
            .collect::<Vec<_>>(),
        prepared_before
            .candidates
            .iter()
            .map(|track| track.score_display.clone())
            .collect::<Vec<_>>()
    );
    let mix_after = daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights).await;
    assert_eq!(mix_signature(&mix_after), mix_signature(&mix_before));
}

struct CountingTransport {
    calls: AtomicUsize,
}

impl MusicBrainzTransport for CountingTransport {
    fn get(&self, _request: TransportRequest) -> Result<TransportResponse, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err("outbound calls are forbidden in this test".into())
    }
}

struct RunningApp {
    address: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for RunningApp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_app(fixture: &Fixture, transport: Arc<CountingTransport>) -> RunningApp {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = MusicBrainzService::with_options(
        fixture.pool.clone(),
        transport,
        Arc::new(SystemClock),
        "http://127.0.0.1:9/ws/2".into(),
        USER_AGENT.into(),
        Duration::ZERO,
    );
    let state = Arc::new(AppState {
        pool: fixture.pool.clone(),
        music_dir: fixture.music_dir.clone(),
        scan_scheduler: scan_lifecycle::ScanScheduler::new(
            fixture.pool.clone(),
            fixture.music_dir.clone(),
            library::ScanOptions {
                batch_size: 25,
                batch_delay: Duration::ZERO,
                test_gate_dir: None,
            },
            up_next::UpNextOptions::default(),
            MixWeights::default(),
            Arc::new(library::ScanCoordinator::new(false)),
            scan_lifecycle::ScanSchedule::default(),
        ),
        mix_cache: Arc::new(MixCache::new()),
        daily_artists_cache: Arc::new(DailyArtistsCache::new()),
        mix_weights: MixWeights::default(),
        musicbrainz: Arc::new(service),
        expected_authorities: Arc::from(vec![address.to_string()]),
    });
    let task = tokio::spawn(async move {
        axum::serve(listener, my_buddy_matt::routes::router(state))
            .await
            .unwrap();
    });
    RunningApp { address, task }
}

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

async fn http_request(
    address: SocketAddr,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: &str,
) -> HttpResponse {
    http_request_with_headers(address, method, path, content_type, body, &[]).await
}

async fn http_request_with_headers(
    address: SocketAddr,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: &str,
    extra_headers: &[(&str, &str)],
) -> HttpResponse {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n");
    if let Some(content_type) = content_type {
        head.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    for (name, value) in extra_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let separator = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap();
    let head = String::from_utf8_lossy(&raw[..separator]);
    let body = String::from_utf8_lossy(&raw[separator + 4..]).into_owned();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|status| status.parse::<u16>().ok())
        .unwrap();
    let headers = lines
        .filter_map(|line| {
            line.split_once(':')
                .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        })
        .collect();
    HttpResponse {
        status,
        headers,
        body,
    }
}

async fn post_feedback_fragment(address: SocketAddr, body: &str) -> HttpResponse {
    http_request_with_headers(
        address,
        "POST",
        "/feedback",
        Some("application/x-www-form-urlencoded"),
        body,
        &[("HX-Request", "true")],
    )
    .await
}

fn html_attribute(tag: &str, name: &str) -> Option<String> {
    let needle = format!(" {name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = start + tag[start..].find('"')?;
    Some(
        tag[start..end]
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&#x27;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    )
}

fn rendered_form<'a>(html: &'a str, marker: &str) -> &'a str {
    html.split("<form")
        .skip(1)
        .find(|form| form.contains(marker))
        .and_then(|form| form.split("</form>").next())
        .unwrap_or_else(|| panic!("no rendered form containing {marker:?}"))
}

fn rendered_control_value(html: &str, marker: &str, name: &str) -> String {
    let form = rendered_form(html, marker);
    form.split('<')
        .skip(1)
        .filter_map(|tag| tag.split('>').next())
        .find(|tag| html_attribute(tag, "name").as_deref() == Some(name))
        .and_then(|tag| html_attribute(tag, "value"))
        .unwrap_or_else(|| panic!("no {name:?} control in form containing {marker:?}"))
}

fn form_encode_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Submit the actual hidden values and clicked button rendered by the server,
/// rather than reconstructing an Undo request from the original action.
fn rendered_form_body(html: &str, marker: &str) -> String {
    let form = rendered_form(html, marker);
    let mut fields = Vec::new();
    for tag in form
        .split('<')
        .skip(1)
        .filter_map(|tag| tag.split('>').next())
    {
        let hidden =
            tag.starts_with("input ") && html_attribute(tag, "type").as_deref() == Some("hidden");
        let button = tag.starts_with("button ");
        if !hidden && !button {
            continue;
        }
        let Some(name) = html_attribute(tag, "name") else {
            continue;
        };
        let value = html_attribute(tag, "value").unwrap_or_default();
        fields.push(format!(
            "{}={}",
            form_encode_component(&name),
            form_encode_component(&value)
        ));
    }
    assert!(
        !fields.is_empty(),
        "form containing {marker:?} had no controls"
    );
    fields.join("&")
}

fn assert_feedback_forms_serialized(html: &str, track_id: i64) {
    let expected_target = format!("#track-feedback-{track_id}");
    let mut matching_forms = 0;
    let mut forms = 0;
    for form in html
        .split("<form")
        .skip(1)
        .filter(|form| form.contains("data-feedback-form"))
    {
        forms += 1;
        let target = html_attribute(form, "hx-target").expect("feedback form target");
        let sync = format!("hx-sync=\"{target}:queue last\"");
        let disabled = format!("hx-disabled-elt=\"{target} button\"");
        assert!(form.contains(&sync), "missing {sync}");
        assert!(form.contains(&disabled), "missing {disabled}");
        if target == expected_target {
            matching_forms += 1;
        }
    }
    assert!(forms > 0, "no feedback forms found");
    assert!(
        matching_forms > 0,
        "no feedback forms found for Track {track_id}"
    );
}

#[tokio::test]
async fn http_form_json_routes_and_server_rendered_controls_work_end_to_end() {
    let fixture = Fixture::new().await;
    let transport = Arc::new(CountingTransport {
        calls: AtomicUsize::new(0),
    });
    let app = start_app(&fixture, transport.clone()).await;

    let track_page = http_request(
        app.address,
        "GET",
        &format!("/tracks/{}", fixture.target.id),
        None,
        "",
    )
    .await;
    assert_eq!(track_page.status, 200);
    for control in [
        "action=\"/feedback\"",
        "hx-post=\"/feedback\"",
        "value=\"like\"",
        "value=\"dislike\"",
        "value=\"not_interested\"",
        "value=\"exclude_artist\"",
        "More feedback",
        "No Track feedback",
        "Details &amp; file information",
        "data-feedback-state=\"idle\"",
        "aria-busy=\"false\"",
        "aria-live=\"polite\"",
        "data-feedback-error",
        "hx-disabled-elt=\"#track-feedback-",
    ] {
        assert!(track_page.body.contains(control), "missing {control}");
    }
    assert!(track_page.body.contains(&format!(
        "hx-target=\"#track-feedback-{}\"",
        fixture.target.id
    )));
    assert_feedback_forms_serialized(&track_page.body, fixture.target.id);
    assert!(track_page.body.contains("data-feedback-identity=\""));
    assert!(!track_page.body.contains("Clear Track feedback"));
    assert!(!track_page.body.contains("Allow Target Artist again"));
    assert!(!track_page.body.contains("value=\"retract\""));
    let mixes_page = http_request(app.address, "GET", "/mixes", None, "").await;
    assert_eq!(mixes_page.status, 200);
    assert!(mixes_page.body.contains("action=\"/feedback\""));
    assert!(mixes_page.body.contains("hx-post=\"/feedback\""));
    assert!(mixes_page.body.contains("value=\"exclude_artist\""));

    let form = format!(
        "track_id={0}&anchor_track_id={0}&context=track%3Ahttp&return_to=%2Ftracks%2F{0}&fragment=track&view_track_id={0}&view_context=view%3Acurrent&signal=like",
        fixture.target.id
    );
    let form_response = http_request(
        app.address,
        "POST",
        "/feedback",
        Some("application/x-www-form-urlencoded"),
        &form,
    )
    .await;
    assert_eq!(form_response.status, 303, "{}", form_response.body);
    assert_eq!(
        form_response.header("location"),
        Some(format!("/tracks/{}", fixture.target.id).as_str())
    );
    assert_eq!(
        track_feedback(&fixture.pool, fixture.host_id, fixture.target.id)
            .await
            .unwrap()
            .unwrap()
            .signal,
        "like"
    );

    let json = json!({
        "track_id": fixture.target.id,
        "anchor_track_id": fixture.target.id,
        "context": "json:http",
        "signal": "dislike",
    })
    .to_string();
    let first = http_request(
        app.address,
        "POST",
        "/api/feedback",
        Some("application/json"),
        &json,
    )
    .await;
    assert_eq!(first.status, 200, "{}", first.body);
    let first: Value = serde_json::from_str(&first.body).unwrap();
    assert_eq!(first["changed"], json!(true));
    assert_eq!(first["feedback"]["signal"], json!("dislike"));
    assert!(first.get("previous_feedback").is_none());
    let mut response_keys = first
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    response_keys.sort_unstable();
    assert_eq!(response_keys, ["changed", "feedback"]);
    let retry = http_request(
        app.address,
        "POST",
        "/api/feedback",
        Some("application/json"),
        &json,
    )
    .await;
    assert_eq!(retry.status, 200, "{}", retry.body);
    let retry: Value = serde_json::from_str(&retry.body).unwrap();
    assert_eq!(retry["changed"], json!(false));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn track_feedback_fragments_show_relevant_state_and_undo_previous_signal() {
    let fixture = Fixture::new().await;
    let transport = Arc::new(CountingTransport {
        calls: AtomicUsize::new(0),
    });
    let app = start_app(&fixture, transport.clone()).await;
    let track_id = fixture.target.id;
    let like = format!(
        "track_id={0}&anchor_track_id={0}&context=track%3Aoriginal&return_to=%2Ftracks%2F{0}&fragment=track&view_track_id={0}&view_context=view%3Acurrent&signal=like",
        track_id
    );

    let liked = post_feedback_fragment(app.address, &like).await;
    assert_eq!(liked.status, 200, "{}", liked.body);
    for expected in [
        "data-feedback-state=\"success\"",
        "Liked. Feedback saved.",
        "Current Track feedback: <strong>Liked</strong>",
        "Clear Track feedback",
        "Undo feedback change",
        "aria-live=\"polite\"",
    ] {
        assert!(liked.body.contains(expected), "missing {expected}");
    }
    assert!(!liked.body.contains("name=\"signal\" value=\"like\""));
    assert!(!liked.body.contains("<main id=\"content\" hx-history-elt>"));
    assert!(!liked.body.contains("<footer id=\"player\""));
    assert!(!liked.body.contains("<!doctype html>"));

    let not_interested = format!(
        "track_id={0}&anchor_track_id={0}&context=track%3Anew&return_to=%2Ftracks%2F{0}&fragment=track&view_track_id={0}&view_context=view%3Acurrent&signal=not_interested",
        track_id
    );
    let changed = post_feedback_fragment(app.address, &not_interested).await;
    assert_eq!(changed.status, 200, "{}", changed.body);
    assert!(
        changed
            .body
            .contains("Current Track feedback: <strong>Not interested</strong>")
    );
    let toast = changed
        .body
        .split("<div class=\"feedback-toast\"")
        .nth(1)
        .and_then(|tail| tail.split("</div>").next())
        .unwrap();
    assert!(toast.contains("value=\"like\""), "{toast}");
    assert!(toast.contains("value=\"track:original\""), "{toast}");

    // Submitting the server-rendered Undo values restores both the prior
    // signal and its context, rather than merely clearing the newest signal.
    assert_eq!(
        rendered_control_value(
            &changed.body,
            "aria-label=\"Undo feedback change\"",
            "view_context"
        ),
        "view:current"
    );
    let undo_body = rendered_form_body(&changed.body, "aria-label=\"Undo feedback change\"");
    let undone = post_feedback_fragment(app.address, &undo_body).await;
    assert_eq!(undone.status, 200, "{}", undone.body);
    assert!(
        undone
            .body
            .contains("Current Track feedback: <strong>Liked</strong>")
    );
    let record = track_feedback(&fixture.pool, fixture.host_id, track_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.signal, "like");
    assert_eq!(record.context, "track:original");

    let clear = format!(
        "track_id={0}&anchor_track_id={0}&context=track%3Aoriginal&return_to=%2Ftracks%2F{0}&fragment=track&view_track_id={0}&view_context=view%3Acurrent&signal=retract",
        track_id
    );
    let cleared = post_feedback_fragment(app.address, &clear).await;
    assert_eq!(cleared.status, 200, "{}", cleared.body);
    assert!(
        cleared
            .body
            .contains("Current Track feedback: <strong>No Track feedback</strong>")
    );
    assert!(!cleared.body.contains("Clear Track feedback"));
    assert!(cleared.body.contains("Undo feedback change"));

    let exclude = format!(
        "artist_id={1}&source_track_id={0}&anchor_track_id={0}&context=track%3Aoriginal&return_to=%2Ftracks%2F{0}&fragment=track&view_track_id={0}&view_context=view%3Acurrent&signal=exclude_artist",
        track_id, fixture.target.artist_id
    );
    let excluded = post_feedback_fragment(app.address, &exclude).await;
    assert_eq!(excluded.status, 200, "{}", excluded.body);
    assert!(
        excluded
            .body
            .contains("Artist excluded: <strong>Target Artist</strong>")
    );
    assert!(excluded.body.contains("Allow Target Artist again"));
    assert!(!excluded.body.contains("Exclude Artist: Target Artist"));

    let dislike = format!(
        "track_id={0}&anchor_track_id={0}&context=track%3Aoriginal&return_to=%2Ftracks%2F{0}&fragment=track&view_track_id={0}&view_context=view%3Acurrent&signal=dislike",
        track_id
    );
    let disliked = post_feedback_fragment(app.address, &dislike).await;
    assert_eq!(disliked.status, 200, "{}", disliked.body);
    assert!(
        disliked
            .body
            .contains("Current Track feedback: <strong>Disliked</strong>")
    );
    assert!(!disliked.body.contains("name=\"signal\" value=\"dislike\""));
    assert!(disliked.body.contains("name=\"signal\" value=\"like\""));
    assert!(
        disliked
            .body
            .contains("name=\"signal\" value=\"not_interested\"")
    );
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn artist_undo_uses_the_actual_target_and_never_switches_the_viewed_track() {
    let fixture = Fixture::new().await;
    let source = fixture.target;
    let viewed = fixture.artist_match;
    assert_ne!(source.id, viewed.id);
    assert_eq!(source.artist_id, viewed.artist_id);
    set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        source.id,
        FeedbackSignal::Like,
        Some("track:source"),
        Some(source.id),
    )
    .await
    .unwrap();
    let transport = Arc::new(CountingTransport {
        calls: AtomicUsize::new(0),
    });
    let app = start_app(&fixture, transport.clone()).await;

    // Only track_id identifies the action. The server must resolve its actual
    // Artist target, while the explicitly identified view remains Track T.
    let exclude = format!(
        "track_id={0}&anchor_track_id={0}&context=action%3Asource&return_to=%2Ftracks%2F{1}&fragment=track&view_track_id={1}&view_context=view%3Acurrent&signal=exclude_artist",
        source.id, viewed.id
    );
    let excluded = post_feedback_fragment(app.address, &exclude).await;
    assert_eq!(excluded.status, 200, "{}", excluded.body);
    assert!(
        excluded
            .body
            .contains(&format!("id=\"track-feedback-{}\"", viewed.id))
    );
    assert!(
        !excluded
            .body
            .contains(&format!("id=\"track-feedback-{}\"", source.id))
    );
    assert!(excluded.body.contains("Allow Target Artist again"));
    assert_eq!(
        excluded.header("HX-Feedback-Container"),
        Some(format!("track-feedback-{}", viewed.id).as_str())
    );
    assert_eq!(
        excluded.header("HX-Feedback-Track-ID"),
        Some(viewed.id.to_string().as_str())
    );
    let identity = excluded.header("HX-Feedback-Identity").unwrap();
    assert!(
        excluded
            .body
            .contains(&format!("data-feedback-identity=\"{identity}\""))
    );
    assert_feedback_forms_serialized(&excluded.body, viewed.id);

    let undo_marker = "aria-label=\"Undo feedback change\"";
    let undo = rendered_form(&excluded.body, undo_marker);
    assert!(!undo.contains("name=\"track_id\""), "{undo}");
    assert_eq!(
        rendered_control_value(&excluded.body, undo_marker, "artist_id"),
        source.artist_id.to_string()
    );
    assert_eq!(
        rendered_control_value(&excluded.body, undo_marker, "source_track_id"),
        source.id.to_string()
    );
    assert_eq!(
        rendered_control_value(&excluded.body, undo_marker, "context"),
        "action:source"
    );
    assert_eq!(
        rendered_control_value(&excluded.body, undo_marker, "view_track_id"),
        viewed.id.to_string()
    );
    assert_eq!(
        rendered_control_value(&excluded.body, undo_marker, "view_context"),
        "view:current"
    );
    assert_eq!(
        rendered_control_value(&excluded.body, undo_marker, "signal"),
        "retract"
    );

    // This is the regression: treating the original track_id-only request as
    // Track retraction would clear Source's Like instead of allowing Artist A.
    let undo_body = rendered_form_body(&excluded.body, undo_marker);
    let allowed = post_feedback_fragment(app.address, &undo_body).await;
    assert_eq!(allowed.status, 200, "{}", allowed.body);
    assert!(
        track_feedback(&fixture.pool, fixture.host_id, source.id)
            .await
            .unwrap()
            .is_some_and(|record| record.signal == "like")
    );
    assert!(
        artist_feedback(&fixture.pool, fixture.host_id, source.artist_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        allowed
            .body
            .contains(&format!("id=\"track-feedback-{}\"", viewed.id))
    );
    assert!(
        !allowed
            .body
            .contains(&format!("id=\"track-feedback-{}\"", source.id))
    );

    // Allow produced a previous Artist row sourced from S. Its restoration
    // Undo keeps that action context/source, but still renders and targets T.
    let restore = rendered_form(&allowed.body, undo_marker);
    assert!(!restore.contains("name=\"track_id\""), "{restore}");
    assert_eq!(
        rendered_control_value(&allowed.body, undo_marker, "signal"),
        "exclude_artist"
    );
    assert_eq!(
        rendered_control_value(&allowed.body, undo_marker, "artist_id"),
        source.artist_id.to_string()
    );
    assert_eq!(
        rendered_control_value(&allowed.body, undo_marker, "source_track_id"),
        source.id.to_string()
    );
    assert_eq!(
        rendered_control_value(&allowed.body, undo_marker, "context"),
        "action:source"
    );
    assert_eq!(
        rendered_control_value(&allowed.body, undo_marker, "view_track_id"),
        viewed.id.to_string()
    );
    assert_eq!(
        rendered_control_value(&allowed.body, undo_marker, "view_context"),
        "view:current"
    );
    let restore_body = rendered_form_body(&allowed.body, undo_marker);
    let restored = post_feedback_fragment(app.address, &restore_body).await;
    assert_eq!(restored.status, 200, "{}", restored.body);
    let exclusion = artist_feedback(&fixture.pool, fixture.host_id, source.artist_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(exclusion.source_track_id, Some(source.id));
    assert_eq!(exclusion.context, "action:source");
    assert!(
        restored
            .body
            .contains(&format!("id=\"track-feedback-{}\"", viewed.id))
    );
    assert!(
        !restored
            .body
            .contains(&format!("id=\"track-feedback-{}\"", source.id))
    );
    assert!(restored.body.contains("Allow Target Artist again"));

    // A subsequent ordinary action rendered into this response targets the
    // viewed Track T, not the exclusion's source Track S.
    let like_marker = "name=\"signal\" value=\"like\"";
    assert_eq!(
        rendered_control_value(&restored.body, like_marker, "track_id"),
        viewed.id.to_string()
    );
    assert_eq!(
        rendered_control_value(&restored.body, like_marker, "view_track_id"),
        viewed.id.to_string()
    );
    let like_body = rendered_form_body(&restored.body, like_marker);
    let liked = post_feedback_fragment(app.address, &like_body).await;
    assert_eq!(liked.status, 200, "{}", liked.body);
    assert!(
        liked
            .body
            .contains(&format!("id=\"track-feedback-{}\"", viewed.id))
    );
    assert_eq!(
        track_feedback(&fixture.pool, fixture.host_id, viewed.id)
            .await
            .unwrap()
            .unwrap()
            .signal,
        "like"
    );
    assert_eq!(
        track_feedback(&fixture.pool, fixture.host_id, source.id)
            .await
            .unwrap()
            .unwrap()
            .signal,
        "like"
    );
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn track_feedback_fragment_errors_preserve_current_state() {
    let fixture = Fixture::new().await;
    let transport = Arc::new(CountingTransport {
        calls: AtomicUsize::new(0),
    });
    let app = start_app(&fixture, transport.clone()).await;
    let track_id = fixture.target.id;
    set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        track_id,
        FeedbackSignal::Like,
        Some("track:original"),
        Some(track_id),
    )
    .await
    .unwrap();

    let invalid = format!(
        "track_id={0}&anchor_track_id={0}&context=track%3Aoriginal&return_to=%2Ftracks%2F{0}&fragment=track&view_track_id={0}&view_context=view%3Acurrent&signal=unknown",
        track_id
    );
    let response = post_feedback_fragment(app.address, &invalid).await;
    assert_eq!(response.status, 400);
    assert!(response.body.contains("invalid_request"));
    let record = track_feedback(&fixture.pool, fixture.host_id, track_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.signal, "like");
    assert_eq!(record.context, "track:original");

    let missing_view = format!(
        "track_id={0}&anchor_track_id={0}&context=track%3Aoriginal&return_to=%2Ftracks%2F{0}&fragment=track&signal=dislike",
        track_id
    );
    let response = post_feedback_fragment(app.address, &missing_view).await;
    assert_eq!(response.status, 400);
    assert!(response.body.contains("view_track_id"));

    let missing_viewed_track = format!(
        "track_id={0}&anchor_track_id={0}&context=track%3Aoriginal&return_to=%2Ftracks%2F{0}&fragment=track&view_track_id=999999&view_context=view%3Acurrent&signal=dislike",
        track_id
    );
    let response = post_feedback_fragment(app.address, &missing_viewed_track).await;
    assert_eq!(response.status, 404);
    let record = track_feedback(&fixture.pool, fixture.host_id, track_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.signal, "like");
    assert_eq!(record.context, "track:original");

    let page = http_request(app.address, "GET", &format!("/tracks/{track_id}"), None, "").await;
    assert_eq!(page.status, 200);
    assert!(
        page.body
            .contains("Current Track feedback: <strong>Liked</strong>")
    );
    assert!(page.body.contains("Clear Track feedback"));
    assert!(!page.body.contains("name=\"signal\" value=\"like\""));
    assert!(
        page.body
            .contains("name=\"signal\" value=\"not_interested\"")
    );
    assert!(page.body.contains("name=\"signal\" value=\"dislike\""));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn candidate_and_saved_mix_feedback_preserve_page_state_with_small_identity_checked_swaps() {
    let fixture = Fixture::new().await;
    let transport = Arc::new(CountingTransport {
        calls: AtomicUsize::new(0),
    });
    let app = start_app(&fixture, transport.clone()).await;
    let candidates = daily(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        &zero_weights(),
    )
    .await;
    let candidate = discovery(&candidates);
    let track_id = candidate.tracks[0].id;
    let saved = save_candidate_for_playback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        &candidate.generation_key,
        track_id,
    )
    .await
    .unwrap();

    let candidate_page = http_request(
        app.address,
        "GET",
        "/mixes?candidate=discovery&genre=off",
        None,
        "",
    )
    .await;
    assert_eq!(candidate_page.status, 200, "{}", candidate_page.body);
    assert!(candidate_page.body.contains("data-play-mix"));
    assert!(candidate_page.body.contains("data-mix-generation-key"));
    assert!(candidate_page.body.contains("data-feedback-disclosure"));
    assert!(candidate_page.body.contains("class=\"track-details\""));
    assert!(candidate_page.body.contains("class=\"mix-inputs\""));
    assert_feedback_forms_serialized(&candidate_page.body, track_id);
    let like_marker = "name=\"signal\" value=\"like\"";
    let candidate_return = format!(
        "/mixes?candidate=discovery&genre=off#{}",
        MixKind::Discovery.anchor_id()
    );
    assert_eq!(
        rendered_control_value(&candidate_page.body, like_marker, "return_to"),
        candidate_return
    );
    assert_eq!(
        rendered_control_value(&candidate_page.body, like_marker, "context"),
        "mix-candidate:discovery"
    );
    assert_eq!(
        rendered_control_value(&candidate_page.body, like_marker, "view_context"),
        "mix-candidate:discovery"
    );
    let candidate_form = rendered_form(&candidate_page.body, like_marker);
    assert!(!candidate_form.contains("hx-target=\"#content\""));
    assert!(!candidate_form.contains("hx-push-url"));
    let candidate_body = rendered_form_body(&candidate_page.body, like_marker);
    let candidate_response = post_feedback_fragment(app.address, &candidate_body).await;
    assert_eq!(
        candidate_response.status, 200,
        "{}",
        candidate_response.body
    );
    assert!(candidate_response.body.contains("data-feedback-identity="));
    for full_content in [
        "<main id=\"content\"",
        "<footer id=\"player\"",
        "data-play-mix",
        "data-feedback-disclosure",
        "class=\"track-details\"",
        "class=\"mix-inputs\"",
    ] {
        assert!(
            !candidate_response.body.contains(full_content),
            "candidate fragment contained {full_content}"
        );
    }
    assert_eq!(
        rendered_control_value(&candidate_response.body, "data-feedback-form", "return_to"),
        candidate_return
    );
    let candidate_identity = candidate_response
        .header("HX-Feedback-Identity")
        .unwrap()
        .to_string();

    let saved_path = format!("/mixes/{}", saved.mix_id);
    let saved_page = http_request(app.address, "GET", &saved_path, None, "").await;
    assert_eq!(saved_page.status, 200, "{}", saved_page.body);
    assert!(
        saved_page
            .body
            .contains(&format!("Saved Mix #{}", saved.mix_id))
    );
    assert!(saved_page.body.contains("data-play-mix"));
    assert!(
        saved_page
            .body
            .contains(&format!("data-mix-id=\"{}\"", saved.mix_id))
    );
    assert!(saved_page.body.contains("data-feedback-disclosure"));
    assert!(saved_page.body.contains("class=\"track-details\""));
    assert!(saved_page.body.contains("class=\"mix-inputs\""));
    assert_feedback_forms_serialized(&saved_page.body, track_id);
    let dislike_marker = "name=\"signal\" value=\"dislike\"";
    assert_eq!(
        rendered_control_value(&saved_page.body, dislike_marker, "return_to"),
        saved_path
    );
    assert_eq!(
        rendered_control_value(&saved_page.body, dislike_marker, "context"),
        format!("saved-mix:{}", saved.mix_id)
    );
    assert_eq!(
        rendered_control_value(&saved_page.body, dislike_marker, "view_context"),
        format!("saved-mix:{}", saved.mix_id)
    );
    let saved_form = rendered_form(&saved_page.body, dislike_marker);
    assert!(!saved_form.contains("hx-target=\"#content\""));
    assert!(!saved_form.contains("hx-push-url"));
    let saved_body = rendered_form_body(&saved_page.body, dislike_marker);
    let saved_response = post_feedback_fragment(app.address, &saved_body).await;
    assert_eq!(saved_response.status, 200, "{}", saved_response.body);
    assert!(
        saved_response
            .body
            .contains("Current Track feedback: <strong>Disliked</strong>")
    );
    for full_content in [
        "<main id=\"content\"",
        "<footer id=\"player\"",
        "class=\"mix-detail\"",
        "data-play-mix",
        "data-feedback-disclosure",
        "class=\"track-details\"",
        "class=\"mix-inputs\"",
    ] {
        assert!(
            !saved_response.body.contains(full_content),
            "saved Mix fragment contained {full_content}"
        );
    }
    assert_eq!(
        rendered_control_value(&saved_response.body, "data-feedback-form", "return_to"),
        saved_path
    );
    let saved_identity = saved_response.header("HX-Feedback-Identity").unwrap();
    assert_ne!(
        candidate_identity, saved_identity,
        "same Track in different Mix views needs distinct delayed-response identities"
    );
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn track_page_keeps_effective_summary_and_file_details_in_disclosure() {
    let fixture = Fixture::new().await;
    store_correction(
        &fixture.pool,
        &CorrectionInput {
            track_id: fixture.target.id,
            user_id: fixture.host_id,
            field: CorrectionField::Title,
            value_key: None,
            operation: CorrectionOperation::Set,
            source: "test".into(),
            raw_value: "  Corrected Target  ".into(),
            idempotency_key: "track-detail-effective-title".into(),
            supersede: false,
        },
    )
    .await
    .unwrap();
    let transport = Arc::new(CountingTransport {
        calls: AtomicUsize::new(0),
    });
    let app = start_app(&fixture, transport.clone()).await;
    let response = http_request(
        app.address,
        "GET",
        &format!("/tracks/{}", fixture.target.id),
        None,
        "",
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let (default_view, details) = response
        .body
        .split_once("<details class=\"track-file-details\">")
        .unwrap();
    assert!(default_view.contains("<h1 id=\"track-page-title\">Corrected Target</h1>"));
    assert!(default_view.contains("data-track-title=\"Corrected Target\""));
    assert!(default_view.contains(&format!(
        "aria-label=\"Play Corrected Target by Target Artist, Track ID {}",
        fixture.target.id
    )));
    assert!(default_view.contains("data-feedback"));
    assert!(!default_view.contains("Target.flac"));
    assert!(!default_view.contains("Preferred Media File"));
    assert!(!default_view.contains("1 bytes"));
    assert!(!default_view.contains("/metadata/corrections/"));
    assert!(details.contains("Details &amp; file information"));
    assert!(details.contains("Effective Metadata"));
    assert!(details.contains("<dd>Corrected Target</dd>"));
    assert!(details.contains("Original Title"));
    assert!(details.contains("<dd>Target</dd>"));
    assert!(details.contains("Target.flac"));
    assert!(details.contains("Preferred Media File"));
    assert!(details.contains("1 bytes"));
    assert!(details.contains("/metadata/corrections/"));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
}

async fn table_snapshot(pool: &SqlitePool, table: &str) -> Value {
    let info = sqlx::query(&format!("PRAGMA table_info(\"{table}\")"))
        .fetch_all(pool)
        .await
        .unwrap();
    let columns = info
        .iter()
        .map(|row| row.try_get::<String, _>("name").unwrap())
        .collect::<Vec<_>>();
    let projection = columns
        .iter()
        .map(|column| format!("quote(\"{column}\")"))
        .collect::<Vec<_>>()
        .join(", ");
    let rows = sqlx::query(&format!(
        "SELECT {projection} FROM \"{table}\" ORDER BY rowid"
    ))
    .fetch_all(pool)
    .await
    .unwrap();
    let values = rows
        .iter()
        .map(|row| {
            (0..columns.len())
                .map(|index| row.try_get::<Option<String>, _>(index).unwrap())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    json!(values)
}

async fn protected_snapshot(pool: &SqlitePool) -> Value {
    let mut snapshot = serde_json::Map::new();
    for table in [
        "tracks",
        "media_files",
        "track_full_listens",
        "playback_sessions",
        "mixes",
        "mix_tracks",
    ] {
        snapshot.insert(table.into(), table_snapshot(pool, table).await);
    }
    Value::Object(snapshot)
}

#[tokio::test]
async fn feedback_and_ranking_make_zero_outbound_calls_and_do_not_modify_protected_tables() {
    let fixture = Fixture::new().await;
    let before = protected_snapshot(&fixture.pool).await;
    let transport = Arc::new(CountingTransport {
        calls: AtomicUsize::new(0),
    });
    let _service = MusicBrainzService::with_options(
        fixture.pool.clone(),
        transport.clone(),
        Arc::new(SystemClock),
        "http://127.0.0.1:9/ws/2".into(),
        USER_AGENT.into(),
        Duration::ZERO,
    );
    let weights = zero_weights();

    set_track_feedback(
        &fixture.pool,
        &fixture.cache,
        fixture.host_id,
        fixture.target.id,
        FeedbackSignal::Like,
        Some("test:offline"),
        None,
    )
    .await
    .unwrap();
    let _ = daily(&fixture.pool, &fixture.cache, fixture.host_id, &weights).await;
    let _ = local(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;
    prepare(&fixture.pool, &weights, "offline").await;
    let _ = prepared(&fixture.pool, fixture.host_id, fixture.anchor.id, &weights).await;

    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
    assert_eq!(protected_snapshot(&fixture.pool).await, before);
}
