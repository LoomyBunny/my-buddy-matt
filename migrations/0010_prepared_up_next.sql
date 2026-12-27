-- Persistent, bounded Up Next preparation. These app-owned tables are the only
-- tables written by post-scan ranking; Library, history, Mixes, and Enrichment
-- remain inputs rather than outputs.

CREATE TABLE up_next_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    scanner_generation TEXT NOT NULL,
    ranker_version TEXT NOT NULL,
    input_fingerprint TEXT NOT NULL,
    input_revision INTEGER NOT NULL,
    ranking_date TEXT NOT NULL,
    weights_fingerprint TEXT NOT NULL,
    candidate_limit INTEGER NOT NULL CHECK (candidate_limit > 0),
    batch_size INTEGER NOT NULL CHECK (batch_size > 0),
    status TEXT NOT NULL CHECK (status IN ('processing', 'completed', 'failed')),
    total_tracks INTEGER NOT NULL DEFAULT 0 CHECK (total_tracks >= 0),
    completed_tracks INTEGER NOT NULL DEFAULT 0 CHECK (completed_tracks >= 0),
    reused_tracks INTEGER NOT NULL DEFAULT 0 CHECK (reused_tracks >= 0),
    last_track_id INTEGER NOT NULL DEFAULT 0,
    failure_message TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    finished_at TEXT,
    UNIQUE (
        user_id,
        scanner_generation,
        ranker_version,
        input_fingerprint,
        input_revision,
        candidate_limit
    )
);

CREATE INDEX up_next_runs_user_created ON up_next_runs (user_id, created_at, id);

CREATE TABLE up_next_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    current_run_id INTEGER REFERENCES up_next_runs(id) ON DELETE SET NULL,
    scan_state TEXT NOT NULL DEFAULT 'idle' CHECK (scan_state IN ('idle', 'scanning', 'failed')),
    -- Full Listen and Enrichment commits increment this in their own write
    -- transaction. Readers and workers can therefore fence old ranking input
    -- revisions without recomputing a Library-wide fingerprint on a click.
    input_revision INTEGER NOT NULL DEFAULT 0,
    failure_message TEXT
);

INSERT INTO up_next_state (id, current_run_id, scan_state, input_revision, failure_message)
VALUES (1, NULL, 'idle', 0, NULL);

CREATE TABLE up_next_lists (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    run_id INTEGER NOT NULL REFERENCES up_next_runs(id) ON DELETE CASCADE,
    status TEXT NOT NULL CHECK (status IN ('ready', 'unavailable')),
    prepared_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (user_id, track_id)
);

CREATE INDEX up_next_lists_run ON up_next_lists (run_id, track_id);

CREATE TABLE up_next_candidates (
    user_id INTEGER NOT NULL,
    anchor_track_id INTEGER NOT NULL,
    position INTEGER NOT NULL CHECK (position >= 0),
    candidate_track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    score REAL NOT NULL,
    PRIMARY KEY (user_id, anchor_track_id, position),
    UNIQUE (user_id, anchor_track_id, candidate_track_id),
    FOREIGN KEY (user_id, anchor_track_id)
        REFERENCES up_next_lists(user_id, track_id) ON DELETE CASCADE
);

CREATE INDEX up_next_candidates_track
    ON up_next_candidates (candidate_track_id, user_id, anchor_track_id);
