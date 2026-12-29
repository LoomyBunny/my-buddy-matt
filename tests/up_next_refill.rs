use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use axum::Json;
use axum::extract::{FromRef, Path as AxumPath, State};
use axum::http::StatusCode;
use chrono::{SecondsFormat, Utc};
use my_buddy_matt::library::{ScanCoordinator, ScanOptions};
use my_buddy_matt::metadata_coverage::corrections::{
    CorrectionField, CorrectionInput, CorrectionOperation, store_correction,
};
use my_buddy_matt::mixes::{MixCache, MixWeights};
use my_buddy_matt::musicbrainz::{
    MusicBrainzService, MusicBrainzTransport, SystemClock, TransportRequest, TransportResponse,
    USER_AGENT,
};
use my_buddy_matt::playback::FullListenRequest;
use my_buddy_matt::routes::{AppState, DailyArtistsCache};
use my_buddy_matt::up_next::{
    PreparedUpNext, RefillError, RefillRequest, RefillState, prepare_refill, refill_handler,
};
use my_buddy_matt::{db, scan_lifecycle, up_next};
use sqlx::SqlitePool;
use tempfile::TempDir;

struct CountingTransport {
    calls: AtomicUsize,
}

impl MusicBrainzTransport for CountingTransport {
    fn get(&self, _request: TransportRequest) -> Result<TransportResponse, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err("outbound calls are forbidden in this test".into())
    }
}

struct Fixture {
    _temp: TempDir,
    music_dir: PathBuf,
    data_dir: PathBuf,
    candidate_limit: usize,
}

impl Fixture {
    fn new(track_count: usize, candidate_limit: usize) -> Self {
        fs::create_dir_all("/tmp/opencode").unwrap();
        let temp = tempfile::Builder::new()
            .prefix("up-next-refill-test-")
            .tempdir_in("/tmp/opencode")
            .unwrap();
        let music_dir = temp.path().join("music");
        let data_dir = temp.path().join("data");
        fs::create_dir_all(&music_dir).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        for index in 0..track_count {
            write_tagged_flac(
                &music_dir.join(format!("track{index}.flac")),
                &format!("Track {index}"),
            );
        }
        Self {
            _temp: temp,
            music_dir,
            data_dir,
            candidate_limit,
        }
    }

    async fn scan(&self) -> (SqlitePool, MixWeights) {
        self.scan_with_weights(MixWeights::default()).await
    }

    async fn scan_with_weights(&self, weights: MixWeights) -> (SqlitePool, MixWeights) {
        let pool = db::open(&self.data_dir).await.unwrap();
        let worker_token = scan_lifecycle::begin_scan(&pool).await.unwrap();
        scan_lifecycle::run_scan(
            pool.clone(),
            self.music_dir.clone(),
            ScanOptions {
                batch_size: 2,
                batch_delay: Duration::ZERO,
                test_gate_dir: None,
            },
            up_next::UpNextOptions {
                batch_size: 2,
                candidate_limit: self.candidate_limit,
                batch_delay: Duration::ZERO,
                test_gate_dir: None,
            },
            weights.clone(),
            Arc::new(ScanCoordinator::new(true)),
            worker_token,
        )
        .await;
        let host_id = load_host_id(&pool).await;
        let status = up_next::status(&pool, host_id, &weights).await.unwrap();
        assert_eq!(status.state, "completed", "{:?}", status.failure_message);
        (pool, weights)
    }
}

fn write_tagged_flac(destination: &Path, title: &str) {
    use lofty::config::WriteOptions;
    use lofty::file::{AudioFile, TaggedFileExt};
    use lofty::tag::{ItemKey, Tag, TagType};

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/track.flac");
    fs::copy(fixture, destination).unwrap();
    let mut tagged = lofty::read_from_path(destination).unwrap();
    tagged.clear();
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.insert_text(ItemKey::TrackTitle, title.to_string());
    tag.insert_text(ItemKey::TrackArtist, "Refill Artist".to_string());
    tag.insert_text(ItemKey::AlbumTitle, "Refill Album".to_string());
    tag.insert_text(ItemKey::AlbumArtist, "Refill Artist".to_string());
    tag.insert_text(ItemKey::Genre, "Rock".to_string());
    tagged.insert_tag(tag);
    tagged
        .save_to_path(destination, WriteOptions::default())
        .unwrap();
}

fn music_snapshot(dir: &Path) -> Vec<(String, Vec<u8>, SystemTime)> {
    let mut snapshot = fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let metadata = fs::metadata(&path).unwrap();
            (
                path.file_name().unwrap().to_string_lossy().into_owned(),
                fs::read(&path).unwrap(),
                metadata.modified().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    snapshot.sort_by(|left, right| left.0.cmp(&right.0));
    snapshot
}

async fn load_host_id(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT id FROM users WHERE role = 'host'")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn track_ids(pool: &SqlitePool) -> Vec<i64> {
    sqlx::query_as::<_, (i64,)>("SELECT id FROM tracks ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.0)
        .collect()
}

async fn prepared(pool: &SqlitePool, weights: &MixWeights, anchor: i64) -> PreparedUpNext {
    up_next::get_prepared_up_next(pool, load_host_id(pool).await, anchor, weights)
        .await
        .unwrap()
        .unwrap()
}

fn ids(tracks: &[my_buddy_matt::mixes::PlayableTrack]) -> Vec<i64> {
    tracks.iter().map(|track| track.id).collect()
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

fn title_correction(user_id: i64, track_id: i64, raw: &str, key: &str) -> CorrectionInput {
    CorrectionInput {
        track_id,
        user_id,
        field: CorrectionField::Title,
        value_key: None,
        operation: CorrectionOperation::Set,
        source: "refill-integration-test".to_string(),
        raw_value: raw.to_string(),
        idempotency_key: key.to_string(),
        supersede: false,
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

async fn stored_candidate_rows(pool: &SqlitePool, anchor: i64) -> Vec<(i64, i64, f64)> {
    sqlx::query_as::<_, (i64, i64, f64)>(
        "SELECT position, candidate_track_id, score FROM up_next_candidates \
         WHERE user_id = (SELECT id FROM users WHERE role = 'host') \
           AND anchor_track_id = ? ORDER BY position",
    )
    .bind(anchor)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn compacted_base_rows(
    pool: &SqlitePool,
    run_id: i64,
    anchor: i64,
    limit: usize,
) -> Vec<(i64, i64, f64)> {
    let limit = i64::try_from(limit).unwrap();
    sqlx::query_as::<_, (i64, i64, f64)>(
        "SELECT position, track_id, base_score FROM (\
           SELECT CASE WHEN anchor.track_id IS NULL THEN candidate.position \
              ELSE candidate.position - (candidate.position > anchor.position) END AS position, \
              candidate.track_id, candidate.base_score \
           FROM up_next_base_order candidate \
           LEFT JOIN up_next_base_order anchor \
             ON anchor.run_id = candidate.run_id AND anchor.track_id = ? \
           WHERE candidate.run_id = ? AND candidate.track_id <> ?\
         ) AS compacted \
         WHERE position < ? ORDER BY position LIMIT ?",
    )
    .bind(anchor)
    .bind(run_id)
    .bind(anchor)
    .bind(limit)
    .bind(limit)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn record_full_listen_for_track(
    pool: &SqlitePool,
    host_id: i64,
    session_id: &str,
    playback_id: &str,
    anchor: i64,
    track_id: i64,
) {
    let duration_ms = sqlx::query_scalar::<_, i64>("SELECT duration_ms FROM tracks WHERE id = ?")
        .bind(track_id)
        .fetch_one(pool)
        .await
        .unwrap();
    let crossed_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let full_listen: FullListenRequest = serde_json::from_value(serde_json::json!({
        "session": {
            "selection": { "kind": "track", "id": anchor },
            "starting_track_id": anchor,
            "starting_track_playback_id": "start-playback",
            "started_at": crossed_at.clone()
        },
        "track_id": track_id,
        "duration_ms": duration_ms,
        "listened_ms": duration_ms,
        "position_ms": duration_ms,
        "crossed_at": crossed_at
    }))
    .unwrap();
    my_buddy_matt::playback::record_full_listen(
        pool,
        host_id,
        session_id,
        playback_id,
        full_listen,
    )
    .await
    .unwrap();
}

async fn candidate_count(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM up_next_candidates")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn protected_counts(pool: &SqlitePool) -> Vec<(&'static str, i64)> {
    let mut counts = Vec::new();
    for table in [
        "tracks",
        "media_files",
        "playback_sessions",
        "track_full_listens",
        "mixes",
        "mix_tracks",
        "track_enrichment",
        "musicbrainz_provider_retry_state",
    ] {
        let count = sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(pool)
            .await
            .unwrap();
        counts.push((table, count));
    }
    counts
}

#[test]
fn public_handler_accepts_the_integrators_existing_app_state() {
    use axum::Router;
    use axum::routing::post;

    let _: Router<Arc<AppState>> = Router::new().route(
        "/api/playback-sessions/:session_id/up-next/refill",
        post(refill_handler),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_refill_handler_makes_zero_provider_transport_calls() {
    let fixture = Fixture::new(7, 3);
    let (pool, weights) = fixture.scan().await;
    let tracks = track_ids(&pool).await;
    let anchor = tracks[3];
    let initial = prepared(&pool, &weights, anchor).await;
    assert_eq!(initial.status, "ready");
    let mut session_tracks = vec![anchor];
    session_tracks.extend(ids(&initial.candidates));

    let transport = Arc::new(CountingTransport {
        calls: AtomicUsize::new(0),
    });
    let service = MusicBrainzService::with_options(
        pool.clone(),
        transport.clone(),
        Arc::new(SystemClock),
        "http://127.0.0.1:9/ws/2".into(),
        USER_AGENT.into(),
        Duration::ZERO,
    );
    let state = Arc::new(AppState {
        pool: pool.clone(),
        music_dir: fixture.music_dir.clone(),
        scan_scheduler: scan_lifecycle::ScanScheduler::new(
            pool.clone(),
            fixture.music_dir.clone(),
            ScanOptions {
                batch_size: 25,
                batch_delay: Duration::ZERO,
                test_gate_dir: None,
            },
            up_next::UpNextOptions::default(),
            weights.clone(),
            Arc::new(ScanCoordinator::new(false)),
            scan_lifecycle::ScanSchedule::default(),
        ),
        mix_cache: Arc::new(MixCache::new()),
        daily_artists_cache: Arc::new(DailyArtistsCache::new()),
        mix_weights: weights.clone(),
        musicbrainz: Arc::new(service),
        expected_authorities: Arc::from(vec!["localhost".to_string()]),
    });

    let premature = RefillRequest {
        queue_index: 0,
        ..request_for(&initial, session_tracks.clone())
    };
    let error = refill_handler(
        State(RefillState::from_ref(&state)),
        AxumPath("outbound-proof".to_string()),
        Json(premature),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status(), StatusCode::CONFLICT);
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);

    let request = request_for(&initial, session_tracks);
    let response = refill_handler(
        State(RefillState::from_ref(&state)),
        AxumPath("outbound-proof".to_string()),
        Json(request),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(response.session_id, "outbound-proof");
    assert_eq!(response.prepared_count, 3);
    assert_eq!(
        ids(&response.candidates),
        vec![tracks[4], tracks[5], tracks[6]]
    );
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refill_requires_exhaustion_and_shared_retries_are_append_only() {
    let fixture = Fixture::new(7, 3);
    let media_before = music_snapshot(&fixture.music_dir);
    let (pool, weights) = fixture.scan().await;
    let host_id = load_host_id(&pool).await;
    let tracks = track_ids(&pool).await;
    let anchor = tracks[3];
    let initial = prepared(&pool, &weights, anchor).await;
    assert_eq!(initial.status, "ready");
    assert_eq!(
        ids(&initial.candidates),
        vec![tracks[0], tracks[1], tracks[2]]
    );
    assert_eq!(initial.refill_run_id, Some(1));
    assert_eq!(initial.refill_after_position, Some(2));
    let count_before = candidate_count(&pool).await;
    let protected_before = protected_counts(&pool).await;

    let mut session_tracks = vec![anchor];
    session_tracks.extend(ids(&initial.candidates));

    // Regression: a fully populated Queue at index zero is not exhaustion,
    // even though its exclusion set contains every initial candidate.
    let premature = RefillRequest {
        queue_index: 0,
        ..request_for(&initial, session_tracks.clone())
    };
    let error = prepare_refill(&pool, host_id, "session-a", premature, &weights)
        .await
        .unwrap_err();
    assert!(matches!(error, RefillError::NotExhausted(_)));
    assert_eq!(candidate_count(&pool).await, count_before);

    // A final-index attestation still needs a consistent exclusion prefix.
    let incomplete = RefillRequest {
        exclude_track_ids: vec![anchor],
        queue_index: 0,
        final_track_playback_id: "final-playback".to_string(),
        ..request_for(&initial, session_tracks.clone())
    };
    let error = prepare_refill(&pool, host_id, "session-a", incomplete, &weights)
        .await
        .unwrap_err();
    assert!(matches!(error, RefillError::NotExhausted(_)));
    assert_eq!(candidate_count(&pool).await, count_before);

    let request = request_for(&initial, session_tracks.clone());
    let first = prepare_refill(&pool, host_id, "session-a", request.clone(), &weights)
        .await
        .unwrap();
    assert_eq!(
        ids(&first.candidates),
        vec![tracks[4], tracks[5], tracks[6]]
    );
    assert_eq!(first.prepared_count, 3);
    assert_eq!(first.reused_count, 0);
    // v3 cursors are prepared-list positions: the initial list holds
    // positions 0..=2 and the refill appends positions 3..=5.
    assert_eq!(first.next_position, 5);
    assert!(first.exhausted);
    assert_eq!(candidate_count(&pool).await, count_before + 3);

    let appended = prepared(&pool, &weights, anchor).await;
    let mut expected = ids(&initial.candidates);
    expected.extend(ids(&first.candidates));
    assert_eq!(ids(&appended.candidates), expected);
    assert_eq!(stored_candidate_ids(&pool, anchor).await, expected);

    let retry = prepare_refill(&pool, host_id, "session-a", request.clone(), &weights)
        .await
        .unwrap();
    assert_eq!(ids(&retry.candidates), ids(&first.candidates));
    assert_eq!(retry.prepared_count, 0);
    assert_eq!(retry.reused_count, 3);
    assert_eq!(retry.next_position, first.next_position);
    assert_eq!(retry.provenance.prepared_at, first.provenance.prepared_at);
    assert_eq!(candidate_count(&pool).await, count_before + 3);

    let mut other_session_tracks = session_tracks;
    other_session_tracks.push(tracks[4]);
    let other = prepare_refill(
        &pool,
        host_id,
        "session-b",
        request_for(&initial, other_session_tracks),
        &weights,
    )
    .await
    .unwrap();
    assert_eq!(ids(&other.candidates), vec![tracks[5], tracks[6]]);
    assert_eq!(
        other.prepared_count, 0,
        "Sessions share valid prepared work"
    );

    let handler = refill_handler(
        State(RefillState::new(pool.clone(), weights.clone())),
        AxumPath("session-handler".to_string()),
        Json(request),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(handler.session_id, "session-handler");
    assert_eq!(handler.prepared_count, 0);
    assert_eq!(ids(&handler.candidates), ids(&first.candidates));

    assert_eq!(protected_counts(&pool).await, protected_before);
    assert_eq!(music_snapshot(&fixture.music_dir), media_before);
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refill_restart_reuses_work_and_a_newer_run_rejects_the_old_session() {
    let fixture = Fixture::new(8, 2);
    let (pool, weights) = fixture.scan().await;
    let host_id = load_host_id(&pool).await;
    let tracks = track_ids(&pool).await;
    let anchor = tracks[0];
    let initial = prepared(&pool, &weights, anchor).await;
    let mut session_tracks = vec![anchor];
    session_tracks.extend(ids(&initial.candidates));
    let request = request_for(&initial, session_tracks);
    let first = prepare_refill(&pool, host_id, "restart-session", request.clone(), &weights)
        .await
        .unwrap();
    assert_eq!(first.prepared_count, 2);
    assert!(!first.exhausted, "the test Library has another global row");
    let before_restart = serde_json::to_value(prepared(&pool, &weights, anchor).await).unwrap();
    let count_before_restart = candidate_count(&pool).await;
    pool.close().await;

    let (pool, weights) = fixture.scan().await;
    let host_id = load_host_id(&pool).await;
    let after_restart = prepared(&pool, &weights, anchor).await;
    assert_eq!(
        serde_json::to_value(after_restart).unwrap(),
        before_restart,
        "unchanged restart reuses candidate rows and provenance byte-for-byte"
    );
    assert_eq!(candidate_count(&pool).await, count_before_restart);
    let retry = prepare_refill(&pool, host_id, "restart-session", request.clone(), &weights)
        .await
        .unwrap();
    assert_eq!(retry.prepared_count, 0);
    assert_eq!(ids(&retry.candidates), ids(&first.candidates));
    assert_eq!(candidate_count(&pool).await, count_before_restart);
    pool.close().await;

    let mut new_weights = MixWeights::default();
    new_weights.genre += 0.10;
    let (pool, new_weights) = fixture.scan_with_weights(new_weights).await;
    let host_id = load_host_id(&pool).await;
    let count_before_stale_retry = candidate_count(&pool).await;
    let error = prepare_refill(&pool, host_id, "restart-session", request, &new_weights)
        .await
        .unwrap_err();
    assert!(matches!(error, RefillError::NotReady(_)));
    assert_eq!(candidate_count(&pool).await, count_before_stale_retry);
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refill_preserves_full_listen_history_and_new_reads_remain_stale() {
    let fixture = Fixture::new(6, 2);
    let (pool, weights) = fixture.scan().await;
    let host_id = load_host_id(&pool).await;
    let tracks = track_ids(&pool).await;
    let anchor = tracks[0];
    let initial = prepared(&pool, &weights, anchor).await;
    let duration_ms = sqlx::query_scalar::<_, i64>("SELECT duration_ms FROM tracks WHERE id = ?")
        .bind(anchor)
        .fetch_one(&pool)
        .await
        .unwrap();
    let full_listen: FullListenRequest = serde_json::from_value(serde_json::json!({
        "session": {
            "selection": { "kind": "track", "id": anchor },
            "starting_track_id": anchor,
            "starting_track_playback_id": "start-playback",
            "started_at": "2026-12-27T09:00:00Z"
        },
        "track_id": anchor,
        "duration_ms": duration_ms,
        "listened_ms": duration_ms,
        "position_ms": duration_ms,
        "crossed_at": "2026-12-27T09:00:01Z"
    }))
    .unwrap();
    my_buddy_matt::playback::record_full_listen(
        &pool,
        host_id,
        "history-session",
        "start-playback",
        full_listen,
    )
    .await
    .unwrap();
    let history_before = sqlx::query_as::<_, (i64, String)>(
        "SELECT id, request_hash FROM track_full_listens ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(history_before.len(), 1);

    let stale_new_read = prepared(&pool, &weights, anchor).await;
    assert_eq!(stale_new_read.status, "stale");
    assert_eq!(stale_new_read.refill_run_id, None);
    assert_eq!(stale_new_read.refill_after_position, None);

    let mut session_tracks = vec![anchor];
    session_tracks.extend(ids(&initial.candidates));
    let request = request_for(&initial, session_tracks);
    let original_revision = initial.provenance.as_ref().unwrap().input_revision;
    let refill = prepare_refill(&pool, host_id, "history-session", request.clone(), &weights)
        .await
        .unwrap();
    assert_eq!(refill.provenance.input_revision, original_revision);
    assert_eq!(
        refill.current_provenance.input_revision,
        original_revision + 1
    );
    assert_eq!(refill.prepared_count, 2);
    let retry = prepare_refill(&pool, host_id, "history-session", request, &weights)
        .await
        .unwrap();
    assert_eq!(retry.prepared_count, 0);

    let history_after = sqlx::query_as::<_, (i64, String)>(
        "SELECT id, request_hash FROM track_full_listens ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(history_after, history_before);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM playback_sessions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(prepared(&pool, &weights, anchor).await.status, "stale");
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refill_suffix_survives_invalidated_reprepare_when_new_run_validates_it() {
    let fixture = Fixture::new(8, 2);
    let (pool, weights) = fixture.scan().await;
    let host_id = load_host_id(&pool).await;
    let tracks = track_ids(&pool).await;
    let anchor = tracks[0];
    let initial = prepared(&pool, &weights, anchor).await;
    assert_eq!(initial.status, "ready");
    assert_eq!(initial.candidates.len(), 2);
    let heard_track = initial.candidates[0].id;

    record_full_listen_for_track(
        &pool,
        host_id,
        "validated-restart-session",
        "heard-playback",
        anchor,
        heard_track,
    )
    .await;
    let stale = prepared(&pool, &weights, anchor).await;
    assert_eq!(stale.status, "stale");
    assert_eq!(stale.refill_run_id, None);
    assert_eq!(stale.refill_after_position, None);

    let mut session_tracks = vec![anchor];
    session_tracks.extend(ids(&initial.candidates));
    let request = request_for(&initial, session_tracks);
    let old_run = initial.refill_run_id.unwrap();
    let original_revision = initial.provenance.as_ref().unwrap().input_revision;
    let refill = prepare_refill(
        &pool,
        host_id,
        "validated-restart-session",
        request.clone(),
        &weights,
    )
    .await
    .unwrap();
    assert_eq!(refill.prepared_count, 2);

    let before_rows = stored_candidate_rows(&pool, anchor).await;
    assert_eq!(before_rows.len(), 4);
    let before_ids = before_rows.iter().map(|row| row.1).collect::<Vec<_>>();
    let old_suffix = before_rows[2..].to_vec();
    assert_eq!(
        old_suffix.iter().map(|row| row.1).collect::<Vec<_>>(),
        ids(&refill.candidates)
    );
    let old_scores = sqlx::query_as::<_, (i64, f64)>(
        "SELECT track_id, base_score FROM up_next_base_scores \
         WHERE run_id = ? ORDER BY track_id",
    )
    .bind(old_run)
    .fetch_all(&pool)
    .await
    .unwrap();
    let old_order = sqlx::query_as::<_, (i64, i64, f64)>(
        "SELECT position, track_id, base_score FROM up_next_base_order \
         WHERE run_id = ? ORDER BY position",
    )
    .bind(old_run)
    .fetch_all(&pool)
    .await
    .unwrap();
    let old_heard_score = old_scores
        .iter()
        .find(|row| row.0 == heard_track)
        .unwrap()
        .1;
    pool.close().await;

    let (pool, weights) = fixture.scan().await;
    let host_id = load_host_id(&pool).await;
    let after = prepared(&pool, &weights, anchor).await;
    assert_eq!(after.status, "ready");
    let new_run = after.refill_run_id.unwrap();
    assert_ne!(new_run, old_run);
    assert_eq!(
        after.provenance.as_ref().unwrap().input_revision,
        original_revision + 1
    );
    assert_eq!(
        after.current_provenance.as_ref().unwrap().input_revision,
        original_revision + 1
    );

    let after_rows = stored_candidate_rows(&pool, anchor).await;
    let expected_new_rows = compacted_base_rows(&pool, new_run, anchor, 4).await;
    assert_eq!(after_rows, expected_new_rows);
    assert_eq!(&after_rows[2..], old_suffix.as_slice());
    assert_eq!(
        after_rows.iter().map(|row| row.1).collect::<Vec<_>>(),
        before_ids
    );
    assert_eq!(ids(&after.candidates), before_ids);

    let new_heard_score = sqlx::query_scalar::<_, f64>(
        "SELECT base_score FROM up_next_base_scores WHERE run_id = ? AND track_id = ?",
    )
    .bind(new_run)
    .bind(heard_track)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_ne!(new_heard_score, old_heard_score);
    assert_eq!(
        sqlx::query_as::<_, (i64, f64)>(
            "SELECT track_id, base_score FROM up_next_base_scores \
             WHERE run_id = ? ORDER BY track_id",
        )
        .bind(old_run)
        .fetch_all(&pool)
        .await
        .unwrap(),
        old_scores
    );
    assert_eq!(
        sqlx::query_as::<_, (i64, i64, f64)>(
            "SELECT position, track_id, base_score FROM up_next_base_order \
             WHERE run_id = ? ORDER BY position",
        )
        .bind(old_run)
        .fetch_all(&pool)
        .await
        .unwrap(),
        old_order
    );

    // v3 cursors are prepared-list positions: the reprepared read's cursor is
    // the last stored list position, which the validated suffix keeps
    // identical to the original refill's next position.
    let new_cursor = sqlx::query_scalar::<_, Option<i64>>(
        "SELECT MAX(position) FROM up_next_candidates \
         WHERE user_id = ? AND anchor_track_id = ?",
    )
    .bind(host_id)
    .bind(anchor)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(after.refill_after_position, new_cursor);
    assert_eq!(new_cursor, Some(refill.next_position));

    let count_before_retry = candidate_count(&pool).await;
    let error = prepare_refill(
        &pool,
        host_id,
        "validated-restart-session",
        request,
        &weights,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, RefillError::NotReady(_)));
    assert_eq!(candidate_count(&pool).await, count_before_retry);
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refill_suffix_is_rebuilt_when_new_run_moves_suffix_track_into_prefix() {
    let fixture = Fixture::new(8, 2);
    let (pool, weights) = fixture.scan().await;
    let host_id = load_host_id(&pool).await;
    let tracks = track_ids(&pool).await;
    let anchor = tracks[0];
    let initial = prepared(&pool, &weights, anchor).await;
    let future_suffix_track = tracks[4];

    record_full_listen_for_track(
        &pool,
        host_id,
        "invalidated-suffix-session",
        "future-suffix-playback",
        anchor,
        future_suffix_track,
    )
    .await;
    let mut session_tracks = vec![anchor];
    session_tracks.extend(ids(&initial.candidates));
    let request = request_for(&initial, session_tracks);
    let refill = prepare_refill(
        &pool,
        host_id,
        "invalidated-suffix-session",
        request,
        &weights,
    )
    .await
    .unwrap();
    assert_eq!(refill.prepared_count, 2);
    let old_rows = stored_candidate_rows(&pool, anchor).await;
    assert_eq!(old_rows.len(), 4);
    assert!(old_rows[2..].iter().any(|row| row.1 == future_suffix_track));
    pool.close().await;

    let (pool, weights) = fixture.scan().await;
    let after = prepared(&pool, &weights, anchor).await;
    assert_eq!(after.status, "ready");
    let new_run = after.refill_run_id.unwrap();
    let expected_base = compacted_base_rows(&pool, new_run, anchor, 2).await;
    assert_eq!(expected_base.len(), 2);
    assert!(expected_base.iter().any(|row| row.1 == future_suffix_track));

    let after_rows = stored_candidate_rows(&pool, anchor).await;
    assert_eq!(after_rows, expected_base);
    assert_eq!(
        after_rows
            .iter()
            .filter(|row| row.1 == future_suffix_track)
            .count(),
        1
    );
    assert_eq!(
        ids(&after.candidates),
        expected_base.iter().map(|row| row.1).collect::<Vec<_>>()
    );
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn correction_stales_new_reads_but_preserves_original_run_refill_order() {
    let fixture = Fixture::new(7, 3);
    let media_before = music_snapshot(&fixture.music_dir);
    let (pool, weights) = fixture.scan().await;
    let host_id = load_host_id(&pool).await;
    let tracks = track_ids(&pool).await;
    let anchor = tracks[3];
    let initial = prepared(&pool, &weights, anchor).await;
    let initial_run = initial.refill_run_id.unwrap();
    let initial_revision = initial.provenance.as_ref().unwrap().input_revision;
    let initial_target = initial.candidates[0].id;
    // Every fixture Track shares one genre, so the anchor's v3 total order is
    // the global base order minus the anchor; the refill continues after the
    // initial list's rows. Compute the expectation from that definition
    // rather than from cursor arithmetic.
    let initial_ids = ids(&initial.candidates);
    let expected = {
        let rows = sqlx::query_as::<_, (i64, f64)>(
            "SELECT track_id, base_score FROM up_next_base_order \
             WHERE run_id = ? AND track_id <> ? ORDER BY position",
        )
        .bind(initial_run)
        .bind(anchor)
        .fetch_all(&pool)
        .await
        .unwrap();
        rows.into_iter()
            .filter(|(track_id, _)| !initial_ids.contains(track_id))
            .take(3)
            .collect::<Vec<_>>()
    };
    assert_eq!(expected.len(), 3);
    let refill_target = expected[0].0;
    let mut session_tracks = vec![anchor];
    session_tracks.extend(ids(&initial.candidates));
    let request = request_for(&initial, session_tracks);

    store_correction(
        &pool,
        &title_correction(
            host_id,
            initial_target,
            "Initial Corrected",
            "refill-initial-title",
        ),
    )
    .await
    .unwrap();
    store_correction(
        &pool,
        &title_correction(
            host_id,
            refill_target,
            "Refill Corrected",
            "refill-next-title",
        ),
    )
    .await
    .unwrap();

    // A correction invalidates new prepared reads, but does not re-rank the
    // Session's already captured original run.
    let stale = prepared(&pool, &weights, anchor).await;
    assert_eq!(stale.status, "stale");
    assert!(stale.candidates.is_empty());
    let refill = prepare_refill(
        &pool,
        host_id,
        "correction-session",
        request.clone(),
        &weights,
    )
    .await
    .unwrap();
    assert_eq!(
        ids(&refill.candidates),
        expected.iter().map(|row| row.0).collect::<Vec<_>>()
    );
    assert_eq!(
        refill
            .candidates
            .iter()
            .map(|track| track.score)
            .collect::<Vec<_>>(),
        expected.iter().map(|row| row.1).collect::<Vec<_>>()
    );
    assert_eq!(refill.candidates[0].title, "Refill Corrected");
    assert_eq!(refill.provenance.input_revision, initial_revision);
    assert_eq!(
        refill.current_provenance.input_revision,
        initial_revision + 2
    );
    let retry = prepare_refill(
        &pool,
        host_id,
        "correction-session",
        request.clone(),
        &weights,
    )
    .await
    .unwrap();
    assert_eq!(retry.prepared_count, 0);
    assert_eq!(ids(&retry.candidates), ids(&refill.candidates));
    assert_eq!(retry.candidates[0].title, "Refill Corrected");

    // A subsequent preparation uses the corrected policy for new initial reads
    // and installs a new run; the old Session is then rejected as before.
    pool.close().await;
    let (pool, weights) = fixture.scan().await;
    let host_id = load_host_id(&pool).await;
    let reprepared = prepared(&pool, &weights, anchor).await;
    assert_eq!(reprepared.status, "ready");
    assert_ne!(reprepared.refill_run_id, Some(initial_run));
    assert_eq!(
        reprepared
            .candidates
            .iter()
            .find(|track| track.id == initial_target)
            .unwrap()
            .title,
        "Initial Corrected"
    );
    let old_session = prepare_refill(&pool, host_id, "correction-session", request, &weights)
        .await
        .unwrap_err();
    assert!(matches!(old_session, RefillError::NotReady(_)));
    assert_eq!(music_snapshot(&fixture.music_dir), media_before);
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ready_empty_list_has_one_idempotent_empty_refill() {
    let fixture = Fixture::new(1, 3);
    let (pool, weights) = fixture.scan().await;
    let host_id = load_host_id(&pool).await;
    let anchor = track_ids(&pool).await[0];
    let initial = prepared(&pool, &weights, anchor).await;
    assert_eq!(initial.status, "ready");
    assert!(initial.candidates.is_empty());
    assert_eq!(initial.refill_after_position, Some(-1));
    let request = request_for(&initial, vec![anchor]);
    let first = prepare_refill(&pool, host_id, "empty-session", request.clone(), &weights)
        .await
        .unwrap();
    assert!(first.candidates.is_empty());
    assert!(first.exhausted);
    assert_eq!(first.next_position, -1);
    assert_eq!(first.prepared_count, 0);
    let retry = prepare_refill(&pool, host_id, "empty-session", request, &weights)
        .await
        .unwrap();
    assert!(retry.candidates.is_empty());
    assert_eq!(retry.prepared_count, 0);
    assert_eq!(candidate_count(&pool).await, 0);
    pool.close().await;
}
