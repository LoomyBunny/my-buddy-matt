INSERT INTO recommendation_feedback (
    id, user_id, track_id, artist_id, source_track_id, anchor_track_id,
    signal, context, schema_version, ranker_version, created_at, updated_at
) VALUES (
    700, 1, 100, NULL, 100, 100,
    'like', 'track:100', 1, 'local-up-next-v2',
    '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
);
