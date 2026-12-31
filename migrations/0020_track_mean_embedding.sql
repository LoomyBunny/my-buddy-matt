-- Capture the mean Discogs-EffNet embedding for sonic similarity (#34).
-- Each non-NULL value contains exactly 1280 little-endian float32 values.
-- Existing Enrichment rows and legacy sidecars without an embedding remain valid.

ALTER TABLE track_enrichment
ADD COLUMN mean_embedding BLOB
CHECK (mean_embedding IS NULL OR length(mean_embedding) = 5120);
