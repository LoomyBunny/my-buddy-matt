-- Replace raw Play Event callbacks with Session-scoped Full Listen occurrences.
-- Raw history is intentionally deleted; Library, Mixes, Mix Tracks, and
-- Enrichment are not touched.

DROP TABLE play_events;

CREATE TABLE playback_sessions (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    selection_kind TEXT NOT NULL CHECK (selection_kind IN ('track', 'album', 'mix')),
    selected_track_id INTEGER REFERENCES tracks(id),
    selected_album_id INTEGER REFERENCES albums(id),
    selected_mix_id INTEGER REFERENCES mixes(id),
    selection_title TEXT NOT NULL,
    starting_track_id INTEGER NOT NULL REFERENCES tracks(id),
    starting_track_playback_id TEXT NOT NULL,
    starting_track_title TEXT NOT NULL,
    starting_track_artist_names TEXT NOT NULL,
    started_at TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    metadata_hash TEXT NOT NULL,
    PRIMARY KEY (user_id, id),
    CHECK (
        (selection_kind = 'track' AND selected_track_id IS NOT NULL
            AND selected_album_id IS NULL AND selected_mix_id IS NULL
            AND selected_track_id = starting_track_id)
        OR
        (selection_kind = 'album' AND selected_album_id IS NOT NULL
            AND selected_track_id IS NULL AND selected_mix_id IS NULL)
        OR
        (selection_kind = 'mix' AND selected_mix_id IS NOT NULL
            AND selected_track_id IS NULL AND selected_album_id IS NULL)
    )
);

CREATE INDEX playback_sessions_user_started
    ON playback_sessions (user_id, started_at, id);
CREATE INDEX playback_sessions_selected_mix
    ON playback_sessions (user_id, selected_mix_id, id)
    WHERE selected_mix_id IS NOT NULL;

CREATE TABLE track_full_listens (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    session_id TEXT NOT NULL,
    track_playback_id TEXT NOT NULL,
    track_id INTEGER NOT NULL REFERENCES tracks(id),
    album_id INTEGER NOT NULL REFERENCES albums(id),
    media_file_id INTEGER REFERENCES media_files(id) ON DELETE SET NULL,
    track_title TEXT NOT NULL,
    track_artist_names TEXT NOT NULL,
    album_title TEXT NOT NULL,
    media_file_path TEXT NOT NULL,
    duration_ms INTEGER NOT NULL CHECK (duration_ms > 0),
    reported_duration_ms INTEGER NOT NULL CHECK (reported_duration_ms > 0),
    duration_source TEXT NOT NULL CHECK (duration_source IN ('library', 'client')),
    listened_ms INTEGER NOT NULL CHECK (listened_ms >= 0),
    position_ms INTEGER NOT NULL CHECK (position_ms >= 0),
    crossed_at TEXT NOT NULL,
    recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    request_hash TEXT NOT NULL,
    FOREIGN KEY (user_id, session_id)
        REFERENCES playback_sessions(user_id, id) ON DELETE CASCADE,
    UNIQUE (user_id, track_playback_id),
    CHECK (listened_ms >= duration_ms / 2 + duration_ms % 2)
);

CREATE INDEX track_full_listens_session_order
    ON track_full_listens (user_id, session_id, crossed_at, id);
CREATE INDEX track_full_listens_track_aggregate
    ON track_full_listens (user_id, track_id, crossed_at, id);
CREATE INDEX track_full_listens_album_aggregate
    ON track_full_listens (user_id, album_id, crossed_at, id);
CREATE INDEX track_full_listens_user_latest
    ON track_full_listens (user_id, crossed_at DESC, id DESC);
