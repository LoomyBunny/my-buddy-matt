-- Materialize the global v2 base ordering once per run. Anchor batches then
-- read only the first candidate_limit + 1 positions instead of executing a
-- window query per anchor.

ALTER TABLE up_next_runs ADD COLUMN order_ready INTEGER NOT NULL DEFAULT 0
    CHECK (order_ready IN (0, 1));

CREATE TABLE up_next_base_order (
    run_id INTEGER NOT NULL REFERENCES up_next_runs(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK (position >= 0),
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    base_score REAL NOT NULL,
    PRIMARY KEY (run_id, position),
    UNIQUE (run_id, track_id)
);
