-- Representative populated state through migration 0015.
-- Feedback and Metadata Corrections are seeded separately after the current
-- migrations so this fixture can prove the 0015 -> current upgrade preserves
-- every old value before adding reviewed current-state objects and the nullable
-- track_enrichment.mean_embedding/music_extractor_summary_json columns.

INSERT INTO users (id, display_name, role, created_at)
VALUES (1, 'Persistence Host', 'host', '2026-01-01T00:00:00.000Z');

INSERT INTO artists (id, name) VALUES (10, 'Persistence Artist');
INSERT INTO albums (id, title, album_artist_id)
VALUES (20, 'Persistence Album', 10);

INSERT INTO tracks (
    id, title, album_id, disc_number, track_number, year, genre, duration_ms,
    normalized_identity_key, created_at, updated_at
) VALUES
    (100, 'First Track', 20, 1, 1, 2026, 'Rock', 1000,
     'first-track|persistence-album|persistence-artist',
     '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
    (101, 'Second Track', 20, 1, 2, 2026, 'Rock', 2000,
     'second-track|persistence-album|persistence-artist',
     '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');

INSERT INTO media_files (
    id, track_id, path, identity_diagnostic, file_size, modified_ns, fidelity_rank,
    created_at, updated_at, genres_version, identifier_version, content_sha256
) VALUES
    (200, 100, 'first.flac', NULL, 1234, 1000, 10,
     '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', 1, 1, 'aaa111'),
    (201, 101, 'second.flac', NULL, 2234, 1000, 10,
     '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', 1, 1, 'bbb222');

UPDATE tracks SET preferred_media_file_id = 200 WHERE id = 100;
UPDATE tracks SET preferred_media_file_id = 201 WHERE id = 101;

INSERT INTO track_artists (track_id, artist_id, position) VALUES
    (100, 10, 0),
    (101, 10, 0);

INSERT INTO scan_status (
    id, state, started_at, finished_at, discovered, added, updated,
    unchanged, skipped, removed, failure_message
) VALUES (
    1, 'completed', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:01.000Z',
    2, 2, 0, 0, 0, 0, NULL
);
INSERT INTO scan_errors (id, path, message)
VALUES (1, 'old-unreadable.flac', 'retained scan diagnostic');

INSERT INTO media_file_genres (
    media_file_id, position, raw_value, normalized_value, source
) VALUES
    (200, 0, 'Rock', 'rock', 'embedded-tag'),
    (201, 0, 'Rock', 'rock', 'embedded-tag');
INSERT INTO track_genres (track_id, normalized_value, source) VALUES
    (100, 'rock', 'embedded-tag'),
    (101, 'rock', 'embedded-tag');

INSERT INTO track_enrichment (
    track_id, analyzer_name, analyzer_version, model_version,
    source_media_file_id, source_media_file_path, source_sha256,
    bpm, musical_key, energy, lufs, lra, true_peak,
    genre_scores_json, features_json, provenance_json,
    created_at, updated_at
) VALUES (
    100, 'essentia', '2.1-beta6-test', 'classifier-test',
    200, 'first.flac', 'aaa111',
    123.5, 'C', 0.25, -14.0, 4.0, -1.0,
    '{"genre_00":0.5}', '{"rms":0.25}', '{"fixture":true}',
    '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
);

INSERT INTO mixes (
    id, user_id, mix_type, theme, generation_key, selection_inputs_json,
    weights_json, created_at
) VALUES (
    300, 1, 'discovery', 'rock', 'persistence-generation',
    '{"anchor_track_id":100}', '{"genre":0.45}',
    '2026-01-01T00:00:00.000Z'
);
INSERT INTO mix_tracks (
    mix_id, position, track_id, score, snapshot_title, snapshot_artist_names,
    snapshot_album_title, snapshot_genres_display, snapshot_bpm,
    snapshot_musical_key, snapshot_energy, snapshot_lufs, snapshot_duration_ms
) VALUES
    (300, 0, 100, 0.9, 'First Track', 'Persistence Artist',
     'Persistence Album', 'Rock', 123.5, 'C', 0.25, -14.0, 1000),
    (300, 1, 101, 0.8, 'Second Track', 'Persistence Artist',
     'Persistence Album', 'Rock', NULL, NULL, NULL, NULL, 2000);

INSERT INTO playback_sessions (
    user_id, id, selection_kind, selected_track_id, selected_album_id,
    selected_mix_id, selection_title, starting_track_id,
    starting_track_playback_id, starting_track_title, starting_track_artist_names,
    started_at, created_at, metadata_hash
) VALUES (
    1, 'persistence-session', 'mix', NULL, NULL,
    300, 'Persistence Mix', 100,
    'persistence-playback', 'First Track', 'Persistence Artist',
    '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:01.000Z', 'fixture-metadata-hash'
);
INSERT INTO track_full_listens (
    id, user_id, session_id, track_playback_id, track_id, album_id, media_file_id,
    track_title, track_artist_names, album_title, media_file_path,
    duration_ms, reported_duration_ms, duration_source, listened_ms, position_ms,
    crossed_at, recorded_at, request_hash
) VALUES (
    400, 1, 'persistence-session', 'persistence-playback', 100, 20, 200,
    'First Track', 'Persistence Artist', 'Persistence Album', 'first.flac',
    1000, 1000, 'library', 600, 600,
    '2026-01-01T00:00:01.000Z', '2026-01-01T00:00:01.000Z', 'fixture-request-hash'
);

INSERT INTO media_file_identifier_observations (
    media_file_id, value_order, tag_format, namespace, key, value, value_hex,
    identifier_kind, is_valid, validation_error, file_size, modified_ns,
    content_sha256, scanned_at
) VALUES (
    200, 0, 'vorbis', 'musicbrainz', 'recordingid',
    '11111111-1111-1111-1111-111111111111', '3131', 'recording', 1, NULL,
    1234, 1000, 'aaa111', '2026-01-01T00:00:00.000Z'
);

INSERT INTO musicbrainz_raw_responses (
    provider, entity_type, mbid, request_variant, version, response_kind,
    http_status, raw_body, source_url, final_url, fetched_at, expires_at,
    retry_after_seconds, license_class, license_url, redirected, modification,
    provenance_json
) VALUES (
    'musicbrainz', 'release', '22222222-2222-2222-2222-222222222222',
    'release-plus-recordings', 1, 'success', 200, x'7b7d',
    'https://example.invalid/source', 'https://example.invalid/final',
    '2026-01-01T00:00:00.000Z', '2026-01-02T00:00:00.000Z', NULL,
    'CC0', 'https://example.invalid/license', 0, 'none', '{"fixture":true}'
);
INSERT INTO musicbrainz_album_raw_responses (
    album_id, provider, entity_type, mbid, request_variant, version
) VALUES (
    20, 'musicbrainz', 'release', '22222222-2222-2222-2222-222222222222',
    'release-plus-recordings', 1
);
INSERT INTO musicbrainz_album_verifications (
    album_id, user_id, release_mbid, state, evidence_json, source_url,
    fetched_at, license_class, license_url, modification, redirected,
    created_at, updated_at
) VALUES (
    20, 1, '22222222-2222-2222-2222-222222222222', 'confirmed', '{"exact":true}',
    'https://example.invalid/source', '2026-01-01T00:00:00.000Z',
    'CC0', 'https://example.invalid/license', 'none', 0,
    '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
);
INSERT INTO musicbrainz_track_verifications (
    album_id, track_id, release_track_mbid, recording_mbid, state,
    evidence_json, updated_at
) VALUES (
    20, 100, '33333333-3333-3333-3333-333333333333',
    '11111111-1111-1111-1111-111111111111', 'confirmed', '{"exact":true}',
    '2026-01-01T00:00:00.000Z'
);
INSERT INTO musicbrainz_release_candidates (
    album_id, release_mbid, position, state, title, artist_names,
    evidence_json, source_url, fetched_at, updated_at
) VALUES (
    20, '22222222-2222-2222-2222-222222222222', 0, 'confirmed',
    'Persistence Album', 'Persistence Artist', '{"score":1}',
    'https://example.invalid/source', '2026-01-01T00:00:00.000Z',
    '2026-01-01T00:00:00.000Z'
);
INSERT INTO musicbrainz_verification_runs (
    id, album_id, user_id, request_kind, release_mbid, state,
    started_at, finished_at, error, retry_after_seconds
) VALUES (
    500, 20, 1, 'verify', '22222222-2222-2222-2222-222222222222',
    'succeeded', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:01.000Z', NULL, NULL
);
INSERT INTO musicbrainz_provider_retry_state (provider, retry_after_at, updated_at)
VALUES ('musicbrainz', '2026-01-01T01:00:00.000Z', '2026-01-01T00:00:00.000Z');

INSERT INTO up_next_runs (
    id, user_id, scanner_generation, ranker_version, input_fingerprint,
    input_revision, ranking_date, weights_fingerprint, candidate_limit,
    batch_size, status, total_tracks, completed_tracks, reused_tracks,
    last_track_id, failure_message, created_at, updated_at, finished_at,
    scored_tracks, score_cursor, order_ready, worker_token, ordered_tracks,
    order_cursor_score, order_cursor_track_id
) VALUES (
    600, 1, 'scanner-generation', 'local-up-next-v2', 'input-fingerprint',
    3, '2026-01-01', 'weights-fingerprint', 25,
    256, 'completed', 2, 2, 2,
    101, NULL, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:01.000Z',
    '2026-01-01T00:00:01.000Z',
    2, 101, 1, 'worker-token', 2,
    0.8, 101
);
INSERT INTO up_next_runs (
    id, user_id, scanner_generation, ranker_version, input_fingerprint,
    input_revision, ranking_date, weights_fingerprint, candidate_limit,
    batch_size, status, total_tracks, completed_tracks, reused_tracks,
    last_track_id, failure_message, created_at, updated_at, finished_at,
    scored_tracks, score_cursor, order_ready, worker_token, ordered_tracks,
    order_cursor_score, order_cursor_track_id
) VALUES (
    601, 1, 'older-scanner-generation', 'local-up-next-v2', 'partial-input-fingerprint',
    2, '2025-12-31', 'weights-fingerprint', 25,
    256, 'processing', 2, 0, 0,
    0, NULL, '2025-12-31T00:00:00.000Z', '2025-12-31T00:00:01.000Z', NULL,
    1, 100, 0, 'partial-worker-token', 1,
    0.9, 100
);
UPDATE up_next_state
SET current_run_id = 600, scan_state = 'idle', input_revision = 3,
    failure_message = NULL, scan_token = 'scan-token'
WHERE id = 1;
INSERT INTO up_next_lists (user_id, track_id, run_id, status, prepared_at) VALUES
    (1, 100, 600, 'ready', '2026-01-01T00:00:01.000Z'),
    (1, 101, 600, 'ready', '2026-01-01T00:00:01.000Z');
INSERT INTO up_next_candidates (
    user_id, anchor_track_id, position, candidate_track_id, score
) VALUES
    (1, 100, 0, 101, 0.8),
    (1, 101, 0, 100, 0.9);
INSERT INTO up_next_genre_profile (run_id, normalized_value, weight)
VALUES (600, 'rock', 1.0);
INSERT INTO up_next_base_scores (run_id, track_id, base_score) VALUES
    (600, 100, 0.9),
    (600, 101, 0.8);
INSERT INTO up_next_base_order (run_id, position, track_id, base_score) VALUES
    (600, 0, 100, 0.9),
    (600, 1, 101, 0.8);

-- An older interrupted run retains independent resumable checkpoints. It has
-- no current lists, so the one-current-list-per-Track invariant remains intact.
INSERT INTO up_next_genre_profile (run_id, normalized_value, weight)
VALUES (601, 'rock', 0.5);
INSERT INTO up_next_base_scores (run_id, track_id, base_score)
VALUES (601, 100, 0.9);
INSERT INTO up_next_base_order (run_id, position, track_id, base_score)
VALUES (601, 0, 100, 0.9);
