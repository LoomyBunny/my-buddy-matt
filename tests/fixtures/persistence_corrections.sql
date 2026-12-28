-- Current-schema (0017+) per-User Metadata Correction provenance.
-- Seed only after metadata_corrections exists; the 0015 fixture remains usable
-- for the historical upgrade test.

INSERT INTO users (id, display_name, role, created_at)
VALUES (2, 'Persistence Member', 'member', '2026-01-01T00:00:00.000Z');

INSERT INTO metadata_corrections (
    id, track_id, user_id, field, value_key, operation, source,
    raw_value, normalized_value, display_value, idempotency_key,
    supersedes_id, created_at
) VALUES
    (800, 100, 1, 'title', '', 'set', 'host-offline-review',
     '  Host Corrected Title  ', 'host corrected title', 'Host Corrected Title',
     'host-correction-0001', NULL, '2026-01-02T00:00:00.000Z'),
    (801, 100, 2, 'title', '', 'set', 'member-offline-review',
     '  Member Corrected Title  ', 'member corrected title', 'Member Corrected Title',
     'member-correction-0001', NULL, '2026-01-02T00:00:01.000Z');
