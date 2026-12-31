-- Capture aggregate-only Essentia MusicExtractor descriptors for sonic similarity (#35).
-- Legacy sidecars/rows remain NULL. The application validates required descriptor
-- paths; SQLite independently guarantees valid JSON and the 200 KiB storage bound.

ALTER TABLE track_enrichment
ADD COLUMN music_extractor_summary_json TEXT
CHECK (
    music_extractor_summary_json IS NULL
    OR (
        json_valid(music_extractor_summary_json)
        AND length(CAST(music_extractor_summary_json AS BLOB)) <= 204800
    )
);
