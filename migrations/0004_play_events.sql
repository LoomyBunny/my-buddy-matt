CREATE TABLE play_events (
    id INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id),
    track_id INTEGER NOT NULL,
    track_title TEXT NOT NULL,
    track_path TEXT NOT NULL,
    event_type TEXT NOT NULL CHECK (event_type IN ('started', 'progress', 'completed', 'skipped')),
    recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    position_ms INTEGER NOT NULL CHECK (position_ms >= 0),
    duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0),
    full_listen INTEGER NOT NULL DEFAULT 0 CHECK (full_listen IN (0, 1))
);

CREATE INDEX play_events_user_track ON play_events (user_id, track_id, id);

CREATE UNIQUE INDEX play_events_single_full_listen
ON play_events (user_id, track_id) WHERE full_listen = 1;
