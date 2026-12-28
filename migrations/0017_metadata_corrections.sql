-- Per-User, append-only Metadata Corrections. These rows are app-owned
-- overlays; no Media File, Track Identity, listening history, saved Mix, or
-- Enrichment table is changed by this migration or by the correction writer.

CREATE TABLE metadata_corrections (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    field TEXT NOT NULL CHECK (field IN (
        'title', 'artist_names', 'album_title', 'genre', 'identifier',
        'enrichment_note'
    )),
    -- Empty for single-value fields, a normalized genre for genre rows, and
    -- an identifier kind for identifier rows.
    value_key TEXT NOT NULL DEFAULT '',
    operation TEXT NOT NULL CHECK (operation IN ('set', 'clear')),
    source TEXT NOT NULL CHECK (length(source) BETWEEN 1 AND 128),
    raw_value TEXT NOT NULL CHECK (length(raw_value) <= 4096),
    normalized_value TEXT NOT NULL CHECK (length(normalized_value) <= 4096),
    -- Server-computed display form (NFC/trimmed for core text, canonical for
    -- genres/identifiers, empty for clear). Raw remains exact provenance.
    display_value TEXT NOT NULL CHECK (length(display_value) <= 4096),
    idempotency_key TEXT NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 128),
    supersedes_id INTEGER REFERENCES metadata_corrections(id) ON DELETE SET NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    UNIQUE (user_id, idempotency_key)
);

-- The latest row for each User/Track/field/key is the effective overlay.
-- Older rows remain immutable provenance, including explicit supersession.
CREATE INDEX metadata_corrections_current
    ON metadata_corrections (user_id, track_id, field, value_key, id DESC);
CREATE INDEX metadata_corrections_track_history
    ON metadata_corrections (track_id, id DESC);
CREATE INDEX metadata_corrections_user_field
    ON metadata_corrections (user_id, field, track_id, value_key);
