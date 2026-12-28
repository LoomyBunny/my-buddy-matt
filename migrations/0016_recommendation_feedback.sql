-- Persistent, explicit per-User recommendation feedback. This migration adds
-- only feedback state; Track identity, Media Files, listening history,
-- Playback Sessions, saved Mixes, and Mix Plays are not changed.

CREATE TABLE recommendation_feedback (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- Exactly one target is set: track_id for Track signals, artist_id for
    -- exclude_artist. source_track_id records the UI origin of an Artist action.
    track_id INTEGER REFERENCES tracks(id) ON DELETE CASCADE,
    artist_id INTEGER REFERENCES artists(id) ON DELETE CASCADE,
    source_track_id INTEGER REFERENCES tracks(id) ON DELETE SET NULL,
    anchor_track_id INTEGER REFERENCES tracks(id) ON DELETE SET NULL,
    signal TEXT NOT NULL CHECK (signal IN (
        'like', 'dislike', 'not_interested', 'exclude_artist'
    )),
    context TEXT NOT NULL CHECK (length(context) BETWEEN 1 AND 128),
    schema_version INTEGER NOT NULL CHECK (schema_version = 1),
    ranker_version TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    CHECK (
        (signal = 'exclude_artist' AND artist_id IS NOT NULL AND track_id IS NULL)
        OR
        (signal IN ('like', 'dislike', 'not_interested')
            AND track_id IS NOT NULL AND artist_id IS NULL)
    )
);

-- One current signal per User and target makes changes and retraction
-- idempotent without allowing context-specific rows to conflict in ranking.
CREATE UNIQUE INDEX recommendation_feedback_user_track
    ON recommendation_feedback (user_id, track_id)
    WHERE track_id IS NOT NULL;
CREATE UNIQUE INDEX recommendation_feedback_user_artist
    ON recommendation_feedback (user_id, artist_id)
    WHERE artist_id IS NOT NULL;
CREATE INDEX recommendation_feedback_user_signal
    ON recommendation_feedback (user_id, signal, track_id, artist_id);
