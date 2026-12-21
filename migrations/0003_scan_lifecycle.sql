CREATE TABLE scan_status_new (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    state TEXT NOT NULL CHECK (state IN ('scanning', 'completed', 'failed')),
    started_at TEXT NOT NULL,
    finished_at TEXT,
    discovered INTEGER NOT NULL DEFAULT 0,
    added INTEGER NOT NULL DEFAULT 0,
    updated INTEGER NOT NULL DEFAULT 0,
    unchanged INTEGER NOT NULL DEFAULT 0,
    skipped INTEGER NOT NULL DEFAULT 0,
    removed INTEGER NOT NULL DEFAULT 0,
    failure_message TEXT
);

INSERT INTO scan_status_new (
    id,
    state,
    started_at,
    finished_at,
    discovered,
    added,
    updated,
    unchanged,
    skipped,
    removed
)
SELECT
    1,
    'completed',
    finished_at,
    finished_at,
    discovered,
    added,
    updated,
    unchanged,
    skipped,
    removed
FROM scan_status;

DROP TABLE scan_status;

ALTER TABLE scan_status_new RENAME TO scan_status;
