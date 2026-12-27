-- Bounded, restartable base-score preparation for local-up-next-v2.
-- Existing v1 runs and lists are retained as stale provenance; new v2 runs
-- score in keyset batches and read candidate prefixes through the index below.

ALTER TABLE up_next_runs ADD COLUMN scored_tracks INTEGER NOT NULL DEFAULT 0
    CHECK (scored_tracks >= 0);
ALTER TABLE up_next_runs ADD COLUMN score_cursor INTEGER NOT NULL DEFAULT 0;

CREATE TABLE up_next_genre_profile (
    run_id INTEGER NOT NULL REFERENCES up_next_runs(id) ON DELETE CASCADE,
    normalized_value TEXT NOT NULL,
    weight REAL NOT NULL,
    PRIMARY KEY (run_id, normalized_value)
);

CREATE TABLE up_next_base_scores (
    run_id INTEGER NOT NULL REFERENCES up_next_runs(id) ON DELETE CASCADE,
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    base_score REAL NOT NULL,
    PRIMARY KEY (run_id, track_id)
);

CREATE INDEX up_next_base_scores_order
    ON up_next_base_scores (run_id, base_score DESC, track_id ASC);
