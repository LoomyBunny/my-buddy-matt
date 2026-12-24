-- Breaking Library rebuild for logical Tracks and their Media Files.
-- Only app-owned tables are changed; Media Files on disk are never accessed.

DROP TABLE track_artists;
DROP TABLE tracks;
DROP TABLE albums;
DROP TABLE artists;

CREATE TABLE artists (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE
);

CREATE TABLE albums (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL,
    album_artist_id INTEGER NOT NULL REFERENCES artists(id),
    UNIQUE (title, album_artist_id)
);

CREATE TABLE tracks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    -- Maintained transactionally by the scanner. Deliberately not a FK to
    -- avoid a circular tracks <-> media_files dependency during insertion.
    preferred_media_file_id INTEGER,
    normalized_identity_key TEXT,
    title TEXT NOT NULL,
    album_id INTEGER NOT NULL REFERENCES albums(id),
    disc_number INTEGER,
    track_number INTEGER,
    year INTEGER,
    genre TEXT,
    duration_ms INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE media_files (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    path TEXT NOT NULL UNIQUE,
    identity_diagnostic TEXT,
    file_size INTEGER NOT NULL,
    modified_ns INTEGER NOT NULL,
    fidelity_rank INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE track_artists (
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    artist_id INTEGER NOT NULL REFERENCES artists(id),
    position INTEGER NOT NULL,
    PRIMARY KEY (track_id, artist_id)
);

CREATE INDEX tracks_album_id ON tracks (album_id);
CREATE INDEX tracks_preferred_media_file_id ON tracks (preferred_media_file_id);
CREATE UNIQUE INDEX tracks_normalized_identity_key
ON tracks (normalized_identity_key)
WHERE normalized_identity_key IS NOT NULL;
CREATE INDEX media_files_track_id ON media_files (track_id);
CREATE INDEX media_files_fidelity ON media_files (track_id, fidelity_rank DESC, path);
CREATE INDEX track_artists_artist_id ON track_artists (artist_id);

-- Preserve the original event rows and snapshots. Legacy rows keep their old
-- numeric ID only as an archival value; API queries expose no current Track ID
-- for them, so a rebuilt Track can never inherit history through ID reuse.
ALTER TABLE play_events ADD COLUMN legacy_track_id INTEGER;
ALTER TABLE play_events ADD COLUMN is_legacy INTEGER NOT NULL DEFAULT 0 CHECK (is_legacy IN (0, 1));
UPDATE play_events SET legacy_track_id = track_id, is_legacy = 1;

DROP INDEX play_events_user_track;
DROP INDEX play_events_single_full_listen;
CREATE INDEX play_events_user_track ON play_events (user_id, track_id, id);
CREATE INDEX play_events_legacy_track ON play_events (user_id, legacy_track_id, id);
CREATE UNIQUE INDEX play_events_single_full_listen
ON play_events (user_id, track_id)
WHERE full_listen = 1 AND is_legacy = 0;
CREATE UNIQUE INDEX play_events_single_legacy_full_listen
ON play_events (user_id, legacy_track_id)
WHERE full_listen = 1 AND is_legacy = 1;
