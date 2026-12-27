-- Provider throttling is independent of purgeable Album/response state.
CREATE TABLE musicbrainz_provider_retry_state (
    provider TEXT PRIMARY KEY,
    retry_after_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
