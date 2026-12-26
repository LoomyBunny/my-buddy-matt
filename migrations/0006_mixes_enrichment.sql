-- Track-level genre provenance, nullable sonic Enrichment, and saved Mixes.
-- Media Files and existing Play Events remain intact; legacy events have NULL mix_id.

ALTER TABLE media_files ADD COLUMN genres_version INTEGER NOT NULL DEFAULT 0;

CREATE TABLE media_file_genres (
    media_file_id INTEGER NOT NULL REFERENCES media_files(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    raw_value TEXT NOT NULL,
    normalized_value TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'embedded-tag',
    PRIMARY KEY (media_file_id, position)
);

CREATE INDEX media_file_genres_normalized
    ON media_file_genres (normalized_value, media_file_id);

-- Track-level genre aggregation: normalized once per logical Track during
-- the scan, aggregating across all of the Track's Media Files. Avoids
-- re-aggregating on every Mix read. Explicit unknowns are retained as
-- rows with normalized_value = 'unknown'.
CREATE TABLE track_genres (
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    normalized_value TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'embedded-tag',
    PRIMARY KEY (track_id, normalized_value)
);

CREATE INDEX track_genres_normalized
    ON track_genres (normalized_value, track_id);

-- Backfill the legacy single display genre for the preferred encoding. Other
-- encodings are initialized by the next scanner pass (genres_version = 0).
INSERT INTO media_file_genres (
    media_file_id, position, raw_value, normalized_value, source
)
SELECT mf.id, 0, t.genre, lower(trim(t.genre)), 'embedded-tag'
FROM tracks t
JOIN media_files mf ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id
WHERE t.genre IS NOT NULL AND trim(t.genre) <> '';

-- Leave genres_version at zero so the next scan performs full Unicode
-- normalization and initializes encodings that had no legacy display genre.
UPDATE media_files SET genres_version = 0;

-- Backfill track_genres from the media_file_genres rows created above.
-- Tracks with no genre get an explicit 'unknown' row.
INSERT INTO track_genres (track_id, normalized_value, source)
SELECT DISTINCT mf.track_id, g.normalized_value, 'embedded-tag'
FROM media_file_genres g
JOIN media_files mf ON mf.id = g.media_file_id
WHERE g.normalized_value <> '';

INSERT OR IGNORE INTO track_genres (track_id, normalized_value, source)
SELECT t.id, 'unknown', 'embedded-tag'
FROM tracks t
WHERE NOT EXISTS (SELECT 1 FROM track_genres tg WHERE tg.track_id = t.id);

-- One active evaluation per Track (confirmed design decision 2026-12-24:
-- Option A, single active row per track_id). Analyzer/model versions and
-- source provenance are recorded; importing a new evaluation explicitly
-- replaces the prior row via ON CONFLICT(track_id) upsert. Historical
-- evaluations are not retained as separate rows.
CREATE TABLE track_enrichment (
    track_id INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
    analyzer_name TEXT NOT NULL,
    analyzer_version TEXT NOT NULL,
    model_version TEXT,
    source_media_file_id INTEGER REFERENCES media_files(id) ON DELETE SET NULL,
    source_media_file_path TEXT,
    source_sha256 TEXT NOT NULL,
    bpm REAL,
    musical_key TEXT,
    energy REAL,
    lufs REAL,
    lra REAL,
    true_peak REAL,
    genre_scores_json TEXT NOT NULL DEFAULT '{}',
    features_json TEXT NOT NULL DEFAULT '{}',
    provenance_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE INDEX track_enrichment_analyzer
    ON track_enrichment (analyzer_name, analyzer_version);

CREATE TABLE mixes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id),
    mix_type TEXT NOT NULL CHECK (mix_type IN ('popular_30', 'popular_90', 'deep_cuts', 'discovery')),
    theme TEXT NOT NULL,
    generation_key TEXT NOT NULL UNIQUE,
    selection_inputs_json TEXT NOT NULL,
    weights_json TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

-- Snapshot columns preserve the display metadata as it was at save time,
-- making the saved Mix a true immutable snapshot independent of later
-- library changes (rescans, preference changes, new enrichment imports).
CREATE TABLE mix_tracks (
    mix_id INTEGER NOT NULL REFERENCES mixes(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    track_id INTEGER NOT NULL REFERENCES tracks(id),
    score REAL NOT NULL DEFAULT 0,
    -- Immutable display snapshot captured at save time.
    snapshot_title TEXT NOT NULL,
    snapshot_artist_names TEXT NOT NULL,
    snapshot_album_title TEXT NOT NULL,
    snapshot_genres_display TEXT NOT NULL,
    snapshot_bpm REAL,
    snapshot_musical_key TEXT,
    snapshot_energy REAL,
    snapshot_lufs REAL,
    snapshot_duration_ms INTEGER NOT NULL,
    PRIMARY KEY (mix_id, position),
    UNIQUE (mix_id, track_id)
);

CREATE INDEX mix_tracks_track ON mix_tracks (track_id, mix_id);
CREATE INDEX mixes_user_created ON mixes (user_id, created_at, id);

ALTER TABLE play_events ADD COLUMN mix_id INTEGER REFERENCES mixes(id);
CREATE INDEX play_events_mix ON play_events (mix_id, id);
CREATE INDEX play_events_user_full_listen_recorded
    ON play_events (user_id, is_legacy, full_listen, recorded_at);
