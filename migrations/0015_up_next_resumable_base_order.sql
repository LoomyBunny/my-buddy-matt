-- Resume global base-order materialization with the same bounded keyset
-- approach as scoring and anchor preparation.

ALTER TABLE up_next_runs ADD COLUMN ordered_tracks INTEGER NOT NULL DEFAULT 0
    CHECK (ordered_tracks >= 0);
ALTER TABLE up_next_runs ADD COLUMN order_cursor_score REAL;
ALTER TABLE up_next_runs ADD COLUMN order_cursor_track_id INTEGER NOT NULL DEFAULT 0;

-- Versions before this migration materialized the ordering in one transaction.
-- Preserve any complete or externally interrupted rows if present, although the
-- old transaction normally means an incomplete run has no ordering rows.
UPDATE up_next_runs
SET ordered_tracks = (
        SELECT COUNT(*) FROM up_next_base_order o WHERE o.run_id = up_next_runs.id
    ),
    order_cursor_score = (
        SELECT o.base_score FROM up_next_base_order o
        WHERE o.run_id = up_next_runs.id
        ORDER BY o.position DESC LIMIT 1
    ),
    order_cursor_track_id = COALESCE((
        SELECT o.track_id FROM up_next_base_order o
        WHERE o.run_id = up_next_runs.id
        ORDER BY o.position DESC LIMIT 1
    ), 0)
WHERE EXISTS (
    SELECT 1 FROM up_next_base_order o WHERE o.run_id = up_next_runs.id
);
