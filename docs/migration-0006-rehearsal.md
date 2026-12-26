# Migration 0006 Rehearsal Report

**Date:** 2026-12-24  
**Target:** Production DB copy (migration 5 → 6)  
**Method:** `docker pause` → `docker cp` → `docker unpause` for atomic consistent copy

## Production DB State (pre-migration)

| Metric | Value |
|--------|-------|
| Migration version | 5 |
| Integrity check | ok |
| Tracks | 58,566 |
| Media Files | 118,478 |
| Play Events | 4 |
| Tracks with legacy genre | 38,156 |
| Preferred Media Files with legacy genre | 38,156 |

## Migration 0006 Results

| Metric | Value |
|--------|-------|
| **Migration time** | **~722 ms** |
| Post-migration version | 6 |
| Post-migration integrity | ok |
| `media_file_genres` rows backfilled | 38,156 |
| Media Files with `genres_version = 0` | 118,478 (all) |
| `mixes` rows | 0 |
| `track_enrichment` rows | 0 |
| Play Events preserved | 4 (all with NULL `mix_id`) |
| Foreign key violations | 0 |

## Genre Reinitialization Cost

Migration 0006 resets `genres_version = 0` on all Media Files, forcing the next
scan to reprocess every file for full Unicode genre normalization.

- **DB write cost:** ~10.6 µs/row × 118,478 files ≈ **1.3 seconds** (measured on copy)
- **Actual scan time:** dominated by file I/O + tag parsing, not DB writes
- The previous full production scan (118,525 discovered) completed successfully
  on migration 5; the same scan with genre extraction adds tag-reading overhead
  per file but no architectural change.

## Findings

1. **Migration is fast and safe.** Sub-second application on a production-scale
   DB. No table rewrites, only additive changes (new columns, new tables, one
   backfill INSERT).
2. **Play Events fully preserved.** All 4 existing events retained with NULL
   `mix_id`, consistent with the legacy-event design.
3. **Genre backfill is correct.** 38,156 rows backfilled from the legacy single
   display genre on preferred Media Files. Non-preferred encodings are
   initialized by the next scan.
4. **Full rescan required.** All 118,478 Media Files will be reprocessed on the
   next scan. This is expected and by design — the migration comment states
   "Leave genres_version at zero so the next scan performs full Unicode
   normalization."
5. **Copy method matters.** `docker cp` on a live WAL database produced an
   inconsistent copy on one attempt (index corruption in `_sqlx_migrations`).
   `docker pause` → `docker cp` → `docker unpause` produces a consistent copy
   with zero downtime.

## Rollback Plan

- Pre-0005 backup: `/tmp/opencode/app-pre-0005-20261224T024934Z.db`
  (SHA-256: `52cd9b91c58abf1e1e956897925399fd004306cfe5928c41b05095c7bbc8274c`)
- Persistent copy: `/data/backups/app-pre-0005-20261224T024934Z.db` (Docker volume)
- Rollback script: `/tmp/opencode/rollback_matt_candidate.sh`
- Migration 0006 is additive; rolling back requires restoring the pre-migration
  DB and restarting the previous binary. Simply starting the old binary against
  the migrated DB is not a valid rollback.

## Recommendation

Migration 0006 is safe to apply. The sub-second migration time and clean
integrity checks support proceeding. The full-library genre rescan is the main
operational cost — schedule it during a low-usage window.
