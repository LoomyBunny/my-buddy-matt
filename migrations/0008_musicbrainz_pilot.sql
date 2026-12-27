-- Read-only MusicBrainz/Picard identity evidence and explicit Album verification.
-- This migration never changes Track identity, Full Listens, Playback Sessions,
-- Mix Plays, saved Mixes, Enrichment, or Media Files on disk.

ALTER TABLE media_files ADD COLUMN identifier_version INTEGER NOT NULL DEFAULT 0;
ALTER TABLE media_files ADD COLUMN content_sha256 TEXT;

CREATE TABLE media_file_identifier_observations (
    media_file_id INTEGER NOT NULL REFERENCES media_files(id) ON DELETE CASCADE,
    value_order INTEGER NOT NULL,
    tag_format TEXT NOT NULL,
    namespace TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    value_hex TEXT NOT NULL,
    identifier_kind TEXT NOT NULL,
    is_valid INTEGER NOT NULL CHECK (is_valid IN (0, 1)),
    validation_error TEXT,
    file_size INTEGER NOT NULL,
    modified_ns INTEGER NOT NULL,
    content_sha256 TEXT NOT NULL,
    scanned_at TEXT NOT NULL,
    PRIMARY KEY (media_file_id, value_order)
);
CREATE INDEX media_file_identifier_kind
    ON media_file_identifier_observations (identifier_kind, value, media_file_id);
CREATE INDEX media_file_identifier_track
    ON media_file_identifier_observations (media_file_id, identifier_kind, value_order);

-- Versioned raw responses let each Album retain the exact version it fetched.
-- Refresh therefore cannot rewrite another Album's offline snapshot/provenance.
CREATE TABLE musicbrainz_raw_responses (
    provider TEXT NOT NULL,
    entity_type TEXT NOT NULL,
    mbid TEXT NOT NULL,
    request_variant TEXT NOT NULL,
    version INTEGER NOT NULL,
    response_kind TEXT NOT NULL CHECK (response_kind IN ('success', 'not_found', 'transient', 'redirect')),
    http_status INTEGER NOT NULL,
    raw_body BLOB NOT NULL,
    source_url TEXT NOT NULL,
    final_url TEXT NOT NULL,
    fetched_at TEXT NOT NULL,
    expires_at TEXT,
    retry_after_seconds INTEGER,
    license_class TEXT NOT NULL,
    license_url TEXT NOT NULL,
    redirected INTEGER NOT NULL CHECK (redirected IN (0, 1)),
    modification TEXT NOT NULL,
    provenance_json TEXT NOT NULL,
    PRIMARY KEY (provider, entity_type, mbid, request_variant, version)
);

CREATE TABLE musicbrainz_album_raw_responses (
    album_id INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    provider TEXT NOT NULL,
    entity_type TEXT NOT NULL,
    mbid TEXT NOT NULL,
    request_variant TEXT NOT NULL,
    version INTEGER NOT NULL,
    PRIMARY KEY (album_id, provider, entity_type, mbid, request_variant, version),
    FOREIGN KEY (provider, entity_type, mbid, request_variant, version)
        REFERENCES musicbrainz_raw_responses(provider, entity_type, mbid, request_variant, version)
        ON DELETE CASCADE
);
CREATE INDEX musicbrainz_raw_logical_version
    ON musicbrainz_raw_responses (provider, entity_type, mbid, request_variant, version DESC);
CREATE INDEX musicbrainz_raw_album
    ON musicbrainz_album_raw_responses (album_id, entity_type, mbid, version DESC);

CREATE TABLE musicbrainz_album_verifications (
    album_id INTEGER PRIMARY KEY REFERENCES albums(id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(id),
    release_mbid TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('candidate', 'confirmed', 'rejected', 'conflict')),
    evidence_json TEXT NOT NULL,
    source_url TEXT NOT NULL,
    fetched_at TEXT NOT NULL,
    license_class TEXT NOT NULL,
    license_url TEXT NOT NULL,
    modification TEXT NOT NULL,
    redirected INTEGER NOT NULL CHECK (redirected IN (0, 1)),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE musicbrainz_track_verifications (
    album_id INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    release_track_mbid TEXT,
    recording_mbid TEXT,
    state TEXT NOT NULL CHECK (state IN ('candidate', 'confirmed', 'rejected', 'conflict')),
    evidence_json TEXT NOT NULL,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (album_id, track_id)
);

CREATE TABLE musicbrainz_release_candidates (
    album_id INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    release_mbid TEXT NOT NULL,
    position INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('candidate', 'confirmed', 'rejected', 'conflict')),
    title TEXT NOT NULL,
    artist_names TEXT NOT NULL,
    evidence_json TEXT NOT NULL,
    source_url TEXT NOT NULL,
    fetched_at TEXT NOT NULL,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (album_id, release_mbid)
);

CREATE TABLE musicbrainz_verification_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    album_id INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(id),
    request_kind TEXT NOT NULL CHECK (request_kind IN ('search', 'verify', 'confirm', 'refresh', 'supplementary')),
    release_mbid TEXT,
    state TEXT NOT NULL CHECK (state IN ('running', 'succeeded', 'rejected', 'conflict', 'retryable_error', 'failed')),
    started_at TEXT NOT NULL,
    finished_at TEXT,
    error TEXT,
    retry_after_seconds INTEGER
);
CREATE INDEX musicbrainz_runs_album_started
    ON musicbrainz_verification_runs (album_id, started_at, id);
