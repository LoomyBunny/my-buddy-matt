# Persistent volume, upgrade, backup, and rollback runbook

This runbook preserves the app-owned SQLite database and processing state across
container replacement. **Routine development updates use direct in-place
container replacement and short, direct checks.** The long
`scripts/persistence_rehearsal.py` drill is not part of the standard procedure;
it is an optional diagnostic for explicitly approved, high-risk schema or
persistence changes with a large, direct impact.

## Non-negotiable safety rules

- Use the **same explicitly named volume** at `/data` for every old, candidate,
  and rollback container. Music is always mounted at `/music:ro`. Media Files
  are never tagged, moved, normalized, or deleted (ADR-0001).
- Never run a rehearsal against the live Instance. The rehearsal driver requires
  `--execute-disposable`, creates a unique `/tmp/opencode` directory, uses unique
  container/volume names and ephemeral loopback ports, and disables image pulls.
  `--cleanup-disposable` is a separate opt-in and only removes volumes created by
  that invocation. Evidence and work directories are otherwise retained.
- Do **not** use `docker compose down -v`, `docker volume rm`, `rm app.db`, or a
  fresh `DATA_DIR` on the Instance/intended volume as a deployment, verification,
  or rollback step. A missing volume is especially dangerous because application
  startup can create a new empty database. Always preflight the expected existing
  `app.db` first. The separate rehearsal `--cleanup-disposable` flag applies only
  to that invocation's unique disposable volume after its report is written; it
  is never a live cleanup or deployment step.
- No routine deployment step deletes or recreates the database. The explicitly
  opt-in restore operation uses SQLite's backup API to overwrite the **existing**
  `app.db`; it refuses to create a missing one and first creates a recovery
  checkpoint. It never unlinks or replaces the database file. Fixture setup may
  overwrite only its unique disposable DB from a verified checkpoint; that is
  not the general restore path.
- No provider request, model download, or other outbound activity is part of
  these procedures (ADR-0004). Image references below are resolved locally and
  rehearsal containers use `--pull=never`.
- Checksums detect accidental corruption; they are not a signature or proof of
  who created a backup. Keep backups on separate storage with appropriate access
  controls and retain more than one generation.
- Routine verification checks should each finish within **10 seconds** and
  exercise direct behavior. A longer check requires explicit maintainer approval
  and a large, direct user or data impact; indirect or duplicative coverage does
  not justify its runtime. An application's normal startup scan is not a test
  gate and need not be awaited during a routine development update.

## State covered

The manifest covers every application table, not just startup health:

- Users, Artists, Albums, Tracks, Track Identity, Media Files, and Track Artists;
- scan diagnostics and lifecycle state;
- Playback Sessions, Full Listens, saved Mixes, immutable Mix Tracks, and Mix
  Plays (derived from Session context and Mix membership, not a separate table);
- embedded/cached genre Metadata, identifier observations, Enrichment, raw
  MusicBrainz responses, Album/Track verification, release candidates, verification
  runs, provider retry state, and recommendation feedback;
- per-User, append-only Metadata Corrections, including raw/normalized/display
  values, source, idempotency keys, supersession, and timestamps;
- prepared Up Next runs, current state, lists, candidates, genre profiles, base
  scores, global base order, cursors, worker/scan fencing, and ranking-input
  provenance, plus G refill continuations: appended candidate rows, updated
  `prepared_at`, pinned run IDs, and the refill cursor derived from global order.

The active Playback Queue is client-held and is not a server database table.
G refill responses append persistent prepared candidates without turning that
active Queue into server-held state. Ephemeral Mix Candidates are intentionally
not persistent state.

## Tools and safety defaults

`scripts/persistence.py` uses only Python's standard library and SQLite:

| Command | Effect | Default safety |
| --- | --- | --- |
| `backup` | SQLite online backup plus logical row manifest and SHA-256 sums | Refuses an existing output directory |
| `verify` | Rechecks file hashes, `integrity_check`, foreign keys, migrations, schema, and every table digest through `mode=ro&immutable=1` | Read-only |
| `snapshot` | Writes a logical manifest for a database | Refuses an existing output; a live main file is not falsely hashed as a checkpoint |
| `compare` | Checks candidate integrity/foreign keys, exact row multisets and storage classes, columns, scan semantics, every prepared run, and current-run reuse | Read-only; exact by default |
| `mark-target` | Records the resolved restore directory and an explicit stopped-app assertion | Requires `--execute`, `--app-stopped`, and `--purpose` |
| `restore` | Verifies the backup and binary floor, checks both WAL checkpoint results, restores through SQLite, and logically verifies the result | Inert without `--execute`; requires a marked existing target and matching binary refs; phase-aware busy-failure reporting |

A backup directory is self-contained and contains exactly:

```text
app.db         checkpointed SQLite database; no WAL sidecar is needed
manifest.json  binary ref, migrations, schema, integrity, counts, and row hashes
SHA256SUMS     SHA-256 for app.db and manifest.json
```

Backup files are mode `0444`. Verification rejects missing/extra files, WAL
sidecars, symlinks, checksum changes, and logical changes. The online backup API
includes committed WAL content; copying only a live `app.db` is not a backup.

`compare` uses grouped multiset differences with `typeof(...)` for every common
column, so changed values, storage classes, and duplicate multiplicity all fail.
Dropped columns and dropped tables always fail; added columns/tables are reported.
Candidate `integrity_check` and `foreign_key_check` must pass. Default comparison
is exact, including scan and prepared-attempt tables. Every existing SQLx ledger
row is preserved by version and checksum; only successful new versions are added
and reported. The intentionally removed legacy `play_events` table has separate
reporting.

The exceptions are explicit and machine-reported:

- `--allow-additions` applies only to reviewed scan-populated Library tables:
  `artists`, `albums`, `tracks`, `track_artists`, `media_files`,
  `media_file_genres`, `track_genres`, and
  `media_file_identifier_observations`. Missing/changed baseline rows still fail.
  Additions to Users, Full Listens, Sessions, Mixes, Enrichment, provider cache,
  feedback, or prepared state are **not** excused by this flag.
- `--allow-scan-changes` permits reviewed `scan_status` attempt replacement and
  invokes diagnostic equivalence for `scan_errors`. The candidate must still have
  a valid singleton `scan_status`. Without the flag, `scan_errors` rows are exact.
  With it, numeric IDs are attempt-scoped and `(path, message)` multisets are
  compared: a cleared diagnostic is accepted only when its path survives in the
  candidate Library with no remaining error; a new diagnostic is accepted only
  for a newly added Library path under `--allow-additions`. Unresolved loss, new
  errors on existing paths, and dropped tables fail. Every accepted resolution or
  new-file diagnostic is reported.
- `--allow-prepared-changes` is for a reviewed ranking-validity change that needs
  a new run or additive checkpoints. Every prior run and its cursors/failure
  provenance remains exact, baseline prepared rows may not disappear, and all
  accepted attempt deltas are reported. Current state must reference its run and
  matching input revision.
- `--require-prepared-reuse` is stricter: run ID, provenance, cursors, lists, and
  progress must match and the candidate must report full reuse. Only the current
  run's `reused_tracks` counter and attempt `scan_token` may change.

Legacy `play_events` is reported separately because migration 0007 intentionally
removed that obsolete raw callback history; no synthetic Playback Sessions are
created from it.

## 1. Record immutable binary references and the compatibility floor

From the repository root, with both images already present locally:

```bash
OLD_IMAGE=my-buddy-matt:previous-reviewed
NEW_IMAGE=my-buddy-matt:candidate-reviewed
OLD_IMAGE_ID="$(docker image inspect --format '{{.Id}}' "$OLD_IMAGE")"
NEW_IMAGE_ID="$(docker image inspect --format '{{.Id}}' "$NEW_IMAGE")"
VOLUME=my-buddy-matt-data
```

Use image IDs, not mutable tags, in backup manifests and evidence. For a
non-container binary, use its actual `sha256:<digest>` as the binary ref.

Migrations are embedded in each binary and applied by SQLx during startup before
the HTTP listener starts. Do not hand-apply migration files or edit the SQLx
ledger. Record the pre/post ledgers from the verified manifests; a failed,
missing, or checksum-mismatched migration stops the gate. Application updates
use only reviewed, embedded migrations and require no manual schema step. The
integrated schema currently includes migrations through 0021 (0018 remains
reserved); the Rust tests declare the exact current migration and application-table
expectations so a future unreviewed schema change fails until those expectations
are reviewed.

**Image-specific evidence:** earlier migration 1–16 large-copy results are not
approval for the current integrated binary or any later build. Rerun the backup,
upgrade/reuse, named-volume, restore, and rollback gates for every new integrated
image and record its immutable image ID.

**Rollback compatibility floor:** an old binary may be started only with a
restored backup whose complete SQLx migration ledger and checksums that binary
supports. The backup's `binary_ref` records the empirically compatible binary.
Never point an older binary directly at the upgraded database and call that a
rollback. Restoring the pre-update DB and then starting the old binary is one
atomic compatibility decision. Historical migrations 0005 and 0007 had explicit
legacy rebuild/removal behavior, so arbitrary ancient backups are not covered by
a current rehearsal. High-risk changes that require rollback proof must rehearse
the exact old-binary/backup/candidate pair. Routine development updates instead
record both image IDs and preserve the old image and stopped container; they do
not require the deep rehearsal in section 3.

## 2. Back up and verify the existing named volume

On the Docker host (or inside the host/VM that can directly access the volume
mountpoint), resolve only the explicitly intended volume:

```bash
VOLUME_PATH="$(docker volume inspect --format '{{.Mountpoint}}' "$VOLUME")"
test -n "$VOLUME_PATH"
test -s "$VOLUME_PATH/app.db"
mkdir -p /safe/persistent/backups

python3 scripts/persistence.py backup \
  --source "$VOLUME_PATH/app.db" \
  --output "/safe/persistent/backups/pre-update-$(date -u +%Y%m%dT%H%M%SZ)" \
  --binary-ref "$OLD_IMAGE_ID" \
  --label 'pre-update deployment gate'
```

The online backup may run while the app is available, but hashing a large
Library is I/O-intensive; schedule it accordingly. It is a consistent
point-in-time checkpoint, not a way to make later writes part of that checkpoint.
For shared or high-risk deployments, stop the app and every direct DB writer and
take a **final quiesced backup** as the rollback baseline. Routine disposable
development updates may instead use direct container replacement with an
existing verified backup and the preserved old image/container when the
maintainer explicitly accepts that lighter gate. Never delete the DB or volume
as a shortcut. Restore also checkpoints the current target first, so post-baseline
writes remain recoverable, but they are not silently treated as part of the older
rollback state. The Essentia sidecar normally writes through HTTP, so stopping
the app also stops its import path.

Set `BACKUP` to the newly created directory, then independently verify it:

```bash
BACKUP=/safe/persistent/backups/pre-update-20261227T000000Z
python3 scripts/persistence.py verify "$BACKUP"
```

Copy the verified three-file backup to separate persistent storage. Do not keep
the only copy inside the same volume.

## 3. Optional deep rehearsal for approved high-risk changes

**This section is not the standard development-deployment procedure.** Use these
drivers only when a schema, migration, persistence, restore, or rollback change
has a large, direct impact and the maintainer explicitly approves the longer
running time. Do not run them merely to repeat an earlier image's result or to
add indirect coverage to a routine player/feature update.

### Representative named-volume fixture

This mode creates seven tagged local FLACs with FFmpeg and configures a
two-candidate prepared limit. It uses real HTTP APIs to create a Full Listen,
valid synthetic Enrichment, a saved Mix, a Mix Play, feedback, and prepared Up
Next lists. It seeds one valid per-User Metadata Correction directly in the
disposable DB (the real D browser suite owns correction HTTP behavior), advances
the ranking revision, and lets the real app prepare a corrected run. It also
populates raw provider responses, Album/Track verification, release candidates,
verification runs, and provider retry state using `example.invalid` provenance
strings; it makes zero provider requests. The synthetic sidecar tests
persistence; it is not Essentia inference or a recommendation-quality result.

The fixture then calls the real `POST
/api/playback-sessions/:session_id/up-next/refill` route. Seven Tracks and the
two-candidate limit guarantee a nonempty continuation. It proves the appended
candidates, advanced cursor, pinned run, and `prepared_at` survive source,
upgrade, named-volume recreation, and rollback restarts. Identical refill
retries immediately and after every restart must return zero prepared writes,
reuse the same continuation, and preserve the stored response/provenance.

```bash
python3 scripts/persistence_rehearsal.py fixture \
  --execute-disposable \
  --old-image "$OLD_IMAGE" \
  --new-image "$NEW_IMAGE" \
  --timeout 1800
```

Add `--cleanup-disposable` only when the unique drill volume should be removed
after the report is written. The fixture mode expects both images to support the
current prepared-Up Next, feedback, Metadata Correction, and refill schemas/APIs;
use upgrade mode for older schemas.

The drill proves idempotent API retries, exact API-visible state across stop /
remove / recreate with the same named volume, full prepared-work reuse, exact
multiset/attempt-aware comparison (including correction provenance, provider
cache, and refill rows), restore, old-binary rollback against the pre-upgrade
source API, and unchanged read-only Music. It checks both the old→new upgrade
and a subsequent same-image recreation.

### Disposable copy of a large DB

First make a new self-contained backup from a **disposable copy**, using the old
image ID as its binary ref. `BACKUP` below is that verified backup, not a live
WAL file:

```bash
python3 scripts/persistence_rehearsal.py upgrade \
  --execute-disposable \
  --source-backup "$BACKUP" \
  --music-dir /path/to/read-only/music \
  --old-image "$OLD_IMAGE" \
  --new-image "$NEW_IMAGE" \
  --minimum-tracks 50000 \
  --anchor-track-id 14302 \
  --timeout 3600
```

Use `--allow-additions` only when the fixed Music folder is expected to add
Library rows during the scan; missing/changed baseline rows still fail. Use
`--require-prepared-reuse` on the first candidate start only when equivalent
prepared work already exists and all ranking inputs are expected to remain
valid. If the old schema had no prepared lists, initial preparation is valid new
work. A reviewed validity change that creates a new run or additive checkpoints
also requires `--allow-prepared-changes`; prior runs and baseline rows remain
protected. In all cases the **second candidate recreation must fully reuse the
first candidate's completed run**, with the same run ID/provenance/cursors and
prepared read. The driver checks this rather than accepting a mere completed
status.

The upgrade mode starts the old binary on a separate source copy first and records
its API state as the rollback oracle. It then uses disposable bind-mounted DB
copies, exact multiset/attempt-aware comparisons, a second recreation, restore of
the source backup, and an old-image rollback start checked against that source
API—not against the upgraded candidate. It writes `report.json` and
machine-readable comparison reports under its unique work directory. A real
large-DB pass must be reported from that evidence; a fixture pass is not a
substitute. Persistence-only drills set `ENRICHMENT_ENABLED=0` by default so
they neither require the Essentia runtime nor start unintended inference; any
override requires a separately reviewed runtime mount and inference approval.

## 4. Direct development deployment (standard procedure)

1. Resolve `OLD_IMAGE_ID` and `NEW_IMAGE_ID` again so evidence cannot silently
   refer to a moved tag. Preserve the old image and stopped old container, and
   retain any existing verified backup. Do not delete or recreate the DB/volume.
2. Stop the old container and every writer using the Instance's normal controlled
   cutover. Rename the old container for evidence rather than removing it.
3. Preflight the **same named volume** before application startup:

   ```bash
   docker run --rm --pull=never --entrypoint /bin/sh \
     -v "$VOLUME":/data:ro "$NEW_IMAGE" \
     -c 'test -s /data/app.db'
   ```

4. Start the candidate with the same named volume, environment, port, and
   read-only Music and Essentia runtime mounts (adjust only the intended
   container name and paths). Enrichment is enabled by default; for an
   explicitly approved app-only deployment, omit the runtime mount and add
   `-e ENRICHMENT_ENABLED=0` instead of allowing a missing-runtime failure:

   ```bash
   docker run -d --pull=never --name my-buddy-matt-candidate \
     -p 127.0.0.1:8080:8080 \
     -v /path/to/music:/music:ro \
     -v /path/to/essentia-runtime:/opt/essentia:ro \
     -v "$VOLUME":/data \
     "$NEW_IMAGE"
   ```

5. Run short checks that directly exercise the update. Cap each HTTP request at
   eight seconds and do not turn the application's normal startup scan into a
   test gate:

   ```bash
   curl --max-time 8 -fsS http://127.0.0.1:8080/healthz
   curl --max-time 8 -fsS http://127.0.0.1:8080/api/status
   curl --max-time 8 -fsS http://127.0.0.1:8080/api/up-next/status
   docker inspect my-buddy-matt-candidate --format '{{json .Mounts}}'
   ```

   Exercise the changed behavior directly with a read-only request, also capped
   at eight seconds. Compare relevant Track/Media File/history/Enrichment counts
   through normal read APIs or read-only SQLite, and confirm Music is still
   mounted read-only. Record the current scan/prepared state without waiting for
   completion; if prepared work is stale or rebuilding, record that fact rather
   than claiming reuse.
6. Leave the accepted candidate running and retain the old image, stopped old
   container, image IDs, and any verified backup. Routine development updates do
   not require a second restart, full prepared-reuse proof, or deep rehearsal.

### High-risk deployment addendum

For an explicitly approved schema, migration, persistence, restore, or rollback
change, additionally require the final quiesced backup in section 2 and the
targeted rehearsal in section 3. After the candidate starts, stop it and create a
post-update checkpoint for direct comparison:

```bash
docker stop my-buddy-matt-candidate
CANDIDATE_BACKUP=/safe/persistent/backups/post-update-20261227T000000Z
python3 scripts/persistence.py backup \
  --source "$VOLUME_PATH/app.db" \
  --output "$CANDIDATE_BACKUP" \
  --binary-ref "$NEW_IMAGE_ID" \
  --label 'post-update verification'
python3 scripts/persistence.py verify "$CANDIDATE_BACKUP"
python3 scripts/persistence.py compare \
  --baseline "$BACKUP" \
  --candidate "$CANDIDATE_BACKUP" \
  --require-prepared-reuse \
  --allow-scan-changes \
  --output /safe/persistent/backups/post-update-comparison.json
```

Add `--allow-additions` only for a reviewed additive Library scan. Omit
`--require-prepared-reuse` and add `--allow-prepared-changes` only for an
explicitly reviewed ranking-validity change; the second-recreation reuse gate in
section 3 still applies. Restart the accepted candidate and verify Full Listens,
Playback Sessions, saved Mixes/Mix Play stats, Metadata, Enrichment, prepared
reads, full prepared reuse, and the read-only Music mount. Retain both verified
backups and the comparison report.

## 5. Restore or roll back

Restore is destructive to the **current logical contents** and therefore requires
explicit opt-in even though it preserves the existing file and makes a recovery
checkpoint. Stop the candidate and every DB writer first. Do not remove the
container volume or database file.

```bash
docker stop my-buddy-matt-candidate
VOLUME_PATH="$(docker volume inspect --format '{{.Mountpoint}}' "$VOLUME")"
test -s "$VOLUME_PATH/app.db"

python3 scripts/persistence.py mark-target \
  --target-dir "$VOLUME_PATH" \
  --purpose 'reviewed rollback to pre-update checkpoint' \
  --app-stopped \
  --execute

python3 scripts/persistence.py restore \
  --backup "$BACKUP" \
  --target-dir "$VOLUME_PATH" \
  --binary-ref "$OLD_IMAGE_ID" \
  --current-binary-ref "$NEW_IMAGE_ID" \
  --execute
```

If the volume already has a marker, inspect that its resolved path and purpose
are still correct instead of bypassing or deleting the marker. The marker records
an administrative assertion; it is not a lock, so independently confirm that the
app and all writers are stopped.

The restore report names a `recovery-*` backup of the pre-restore current state
and records both WAL checkpoint results. A busy **pre-restore** checkpoint aborts
before the SQLite overwrite. A failure **after** the overwrite (including a busy
post-restore checkpoint or logical verification failure) leaves the target
modified and unverified: the command writes `restore-failure-*.json` with the
phase, target state, checkpoints, and recovery path, and includes that path in
the raised error. Do not start the app after such a failure; quiesce it, preserve
the evidence, and recover from the named checkpoint or retry deliberately.
Verification failures before the recovery checkpoint is complete do not overwrite
the target. Verify and copy the recovery checkpoint to separate storage as well.
The restore command returns success only after the complete restored logical
manifest passes.

Preflight and start the **old** image with the same volume:

```bash
docker run --rm --pull=never --entrypoint /bin/sh \
  -v "$VOLUME":/data:ro "$OLD_IMAGE" \
  -c 'test -s /data/app.db'

docker run -d --pull=never --name my-buddy-matt-rollback \
  -p 127.0.0.1:8080:8080 \
  -v /path/to/music:/music:ro \
  -v "$VOLUME":/data \
  "$OLD_IMAGE"
```

Verify health, Library/history reads, the restored migration ledger, and the
expected prepared state supported by that old binary. Compare these reads with
the old/source API captured before upgrade, not with the upgraded candidate.
Check Metadata over HTTP only when that old binary provides the route; the
restored DB manifest and row comparison still verify cached Metadata when the old
HTTP route is absent. Do not require an Up Next endpoint that the old schema did
not yet have. The successful old-image start against the restored backup is the
empirical compatibility-floor evidence; it is not permission to start that old
image against the candidate DB.

## 6. Verification selection

Routine development updates use the short, direct checks in section 4, not the
full suites or deep rehearsals below. Run a longer suite only when its direct
impact justifies its runtime and the maintainer explicitly approves it. For
approved high-risk persistence work, run the focused migration and backup tests
from the repository root:

```bash
cargo test --locked -- --test-threads=1
TMPDIR=/tmp/opencode python3 -m unittest discover -s tests -p 'test_*.py' -v
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
```

The Rust tests build a real migration-0015 DB with every old application table
populated, upgrade through every current migration, and compare every existing
row plus the old ledger prefix. Only reviewed new tables and ledger rows are
allowed, plus migrations 0020/0021's reviewed nullable
`track_enrichment.mean_embedding` and `track_enrichment.music_extractor_summary_json`
columns; that upgrade must preserve every older value and initialize both new
columns to NULL. Migration 0021 also checks summary JSON validity and its
204,800-byte limit without rebuilding the table. They then seed feedback and populated per-User Metadata Corrections and
prove repeated runs and close/reopen are idempotent. Another test populates every
current table and repeats the current migrator. Explicit current migration/table
expectations make a future unreviewed schema change fail. Snapshots include SQL
types/values, blobs, nulls, schema SQL, prepared cursors/refill rows, correction
provenance, and ranking provenance; they are not startup-only checks.

The Python tests prove committed-WAL backup inclusion, self-contained immutable
verification, tamper rejection, no-overwrite behavior, safe-by-default restore,
marker and binary-ref enforcement, existing-inode WAL-target restore, pre/post
busy-WAL failure handling and recovery reports, dropped-column and
duplicate-multiplicity detection, scoped additions, migration-ledger tamper
detection, explicit scan-status replacement with diagnostic resolution
equivalence, prior-run/cursor protection, prepared identity/provenance/full-reuse
checks, and dynamic correction/refill-row preservation. Separate driver tests
prove the explicit opt-in, unique/live-name guards, no-cleanup default,
cleanup-failure retry, disabled image pulls, read-only Music mounts, and small
candidate-limit environment propagation. Run the
Rust suite serially when container drills are active so process startup contention
is not mistaken for a persistence failure.

Only for an explicitly approved high-risk change, run the applicable disposable
fixture and large-DB rehearsals in section 3; they are not standard development
verification. Record the actual report paths, image IDs, source/candidate counts,
migration ledgers, comparison results, prepared run ID/reuse counts, correction
IDs/revisions, refill cursors and retry counts, restore recovery checkpoint,
rollback binary, and any limitations. Never convert an unrun large-DB drill or an
earlier image's result into a claimed pass for the current binary.

## 7. If an empty or wrong Instance appears

Stop the container immediately. Do not scan, insert data, delete the new DB, or
remove the volume. Confirm the container's actual `/data` mount and the volume
name/mountpoint. Preserve the accidental DB through the restore command's
recovery checkpoint, then restore the correct verified backup into the explicitly
marked existing target and start only the binary compatible with that backup.

## Limits

- The client-held active Playback Queue and ephemeral Mix Candidates are not
  database state by design; prepared Up Next lists and Session/Full Listen history
  are the persistent processing/history state covered here.
- Legacy raw `play_events` removed by migration 0007 are not silently recreated.
- `scan_status` is attempt state that the application replaces on rescan; its
  reviewed delta requires the explicit scan flag and is reported. `scan_errors`
  is exact by default and otherwise uses the reported resolution/new-file
  equivalence above, so unresolved diagnostic loss cannot be excused. Prior
  prepared runs and cursors are never exempted.
- A restore marker cannot detect an independent writer; operational quiescence is
  required.
- Logical row hashing and `integrity_check` can take substantial time on a large
  Library. They are deliberate verification costs, not reasons to reduce the check
  to startup or row counts.
