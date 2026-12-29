# Metadata enrichment runs in staged waves and is idempotent

> ADR-0013 supersedes Wave 3's external Python/location and changed-file rerun policy for automatic startup: any existing Track Enrichment row is skipped, and deliberate reanalysis uses an explicit batch.

Enrichment is split into waves of increasing cost so a large library becomes usable quickly: Wave 0 discovers files and creates Track stubs; Wave 1 reads embedded tags via `lofty` without decoding audio; Wave 2 reconciles and normalizes metadata; Wave 3 runs slow background analysis (sonic features, mood/genre inference, lyric keywords). Each file's completion is persisted per stage, so restarts and rescans only re-run stages for files whose size/mtime changed — no duplicated work. Missing-tag recovery (fingerprinting and external lookup) runs after Wave 3 as an optional later analyzer and is surfaced to the user as a website notification with a user-triggered fast path.

**Considered Options**: a single synchronous full-analysis pass (rejected: makes large libraries unusable for a long time before anything can be played); a Python sidecar (rejected in favour of in-process Rust worker threads to keep the single binary/container simple).
