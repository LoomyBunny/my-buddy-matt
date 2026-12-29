-- Anchor-aware prepared Up Next for local-up-next-v3 (#31).
--
-- v2 gave every anchor a prefix of the global base-score ordering, so a
-- globally popular but unrelated Track could lead an anchor's list. v3
-- materializes each Track's Effective Metadata genres once per run and a
-- per-genre base ordering once per run. Anchor batches then merge only the
-- first candidate_limit + 1 rows of the anchor's own genres (genuine matches,
-- base_score DESC / Track ID ASC; the extra row absorbs the anchor's own
-- prefix position) and backfill neutrally from the global order. Storage
-- grows with Track-genre pairs, not anchors x Library, and no complete
-- per-anchor ordering is materialized.
--
-- Like migrations 0016 and 0017, this migration adds new run-scoped objects
-- only: every existing table's SQL and rows remain byte-identical after
-- upgrade. Existing v2 runs and lists are retained as stale provenance; the
-- ranker version check makes them invalid for new reads and Session refills.

CREATE TABLE up_next_track_genres (
    run_id INTEGER NOT NULL REFERENCES up_next_runs(id) ON DELETE CASCADE,
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    normalized_value TEXT NOT NULL,
    PRIMARY KEY (run_id, track_id, normalized_value)
);

CREATE INDEX up_next_track_genres_value
    ON up_next_track_genres (run_id, normalized_value, track_id);

CREATE TABLE up_next_genre_order (
    run_id INTEGER NOT NULL REFERENCES up_next_runs(id) ON DELETE CASCADE,
    normalized_value TEXT NOT NULL,
    position INTEGER NOT NULL CHECK (position >= 0),
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    base_score REAL NOT NULL,
    PRIMARY KEY (run_id, normalized_value, position),
    UNIQUE (run_id, normalized_value, track_id)
);

-- One-row-per-run checkpoint for the genre materialization phase, kept out of
-- up_next_runs so the upgrade never alters an existing table.
CREATE TABLE up_next_genre_state (
    run_id INTEGER PRIMARY KEY REFERENCES up_next_runs(id) ON DELETE CASCADE,
    ready INTEGER NOT NULL CHECK (ready IN (0, 1))
);
