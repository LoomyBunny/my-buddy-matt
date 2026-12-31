# Repeatable local Essentia batch runner

`scripts/essentia_batch.py` defaults to **one automatic backfill pass** over every current **Preferred Media File** whose Track has no Enrichment row, importing results through `POST /api/enrichment/import`. `--no-auto-scan` disables that implicit selection; `--album-id` or repeated `--track-id` selects an explicit run instead. The tool writes versioned sidecars and resumable state outside the Music folder.

The batch command itself is not a continuous scheduler: it exits after its pass. The container entrypoint runs it once through `scripts/essentia_service.py`; later ingestion is handled by a later container start or an explicit run. Picard/MusicBrainz identity work is separate and is never called by this tool.

## Same-container startup service

The image entrypoint is `scripts/essentia_container.py`. It supervises the Rust app and one Enrichment subprocess in the **same container**. The service waits for app health and for the initial Library scan started by that app process, so a previous container's `completed` row cannot release it early. It then invokes one automatic batch and exits; the supervisor does not restart a completed or failed batch in a loop. The app stays available if Enrichment fails, and the next container start retries selection.

Automatic selection skips **every Track with an existing Enrichment row**, including stale rows or rows whose scanner hash is null. This is deliberately stricter than source-currency checks: restarts never reanalyze an already-scanned song. The runner rechecks after analysis, and automatic HTTP imports add `require_absent: true`; the app repeats that check inside its immediate write transaction and returns HTTP 409 instead of overwriting a row committed by a competing importer. Use an explicit Album/Track run when deliberate reanalysis is wanted. If analysis finished but its import was interrupted, the Track still has no row; persistent state under `/data/enrichment/output` reuses the sidecar and retries only the import.

Mount the pinned runtime read-only at `/opt/essentia`, with this layout:

```text
/opt/essentia/
  venv/lib/python3.12/site-packages/  # Essentia, NumPy, PyYAML, and six
  models/                            # the four pinned graphs/metadata files
```

The image supplies Python 3.12 and FFmpeg and loads packages from that mount. Do not mount host `/usr`, `/lib`, `/lib64`, the repository, or the Docker socket. Set `ENRICHMENT_ENABLED=0` or create `/data/enrichment/opt-out` to disable the startup service; the opt-out is latched until the next container start. Invalid Enrichment configuration or a missing runtime disables/reports the Enrichment failure without preventing the app from starting. `ENRICHMENT_POLL_SECONDS` controls the health/scan wait interval (default `1`). New files added while the container remains up wait for a later container start or an explicit batch.

## Safety and offline behavior

- The Library SQLite database is opened with SQLite `mode=ro` and `PRAGMA query_only=ON`.
- Media Files are opened read-only for SHA-256 and analysis. The runner never tags, moves, normalizes, or otherwise writes them. The output directory must be outside the Music folder.
- The runner contains no downloader, crawler, scheduler, or resident background mode. The default invocation performs one automatic backfill pass and exits. It never contacts AcousticBrainz or MusicBrainz. Model URLs in sidecars are provenance strings, not requests.
- Without `--import`, the runner makes **no HTTP requests**. Analysis can run with networking disabled after the separate setup steps below.
- `--import` makes one POST per Track that needs import to exactly `<--base-url>/api/enrichment/import`. It does not use proxies or follow redirects. The default is loopback; the existing route has no authentication, so use it only on a trusted local Instance.
- Essentia, NumPy, and TensorFlow imports are optional and delayed until real analyzer construction. The unit tests use a fake analyzer and need none of those packages.

## License and quality caveats (unresolved)

**Do not redistribute the models or use this pilot commercially.** The official model page describes the MTG models as CC BY-NC-SA 4.0, while the downloaded `MODEL-LICENSE.txt` heading/legal text says CC BY-NC-ND 4.0 and also contains a BY-NC-SA link. This conflict is unresolved; seek MTG clarification before production, distribution, or paid features. The Essentia wheel metadata inspected by the spike declares AGPL-3.0-only. See [the feasibility report](research/essentia-spike/REPORT.md).

The 87 MTG-Jamendo outputs are independent, multi-label sigmoid scores, not mutually exclusive probabilities. The `0.5` threshold is illustrative and uncalibrated. The spike ran one complete FLAC successfully; it was not a representative accuracy evaluation. Its cited classifier test PR-AUC `0.20` and ROC-AUC `0.88` are model metadata, not a quality guarantee for this Library. Validate a representative labeled set before using scores for recommendations. Fixed-batch Discogs-EffNet can fail on short inputs, CPU inference can use substantial memory (about 759 MiB peak RSS in the single spike), and FFmpeg true peak can exceed 0 dBFS; values are preserved rather than clipped.

## Separate explicit setup (downloads occur only here)

The confirmed spike platform was Linux x86_64, CPython 3.12, `essentia-tensorflow==2.1b6.dev1389` (reported by Essentia as `2.1-beta6-dev`), NumPy 1.26.4, PyYAML 6.0.2, and six 1.17.0. The wheel bundles libtensorflow 2.5.0; do **not** also install the non-TensorFlow `essentia` package. Other platforms may need a different explicitly verified wheel and are not covered by the spike hashes.

Install FFmpeg separately with your OS package manager if it is not already available. For example, on Ubuntu this is an explicit setup action:

```bash
sudo apt-get install ffmpeg
```

Choose a setup directory outside the repository and Music folder, then create the virtualenv and install the four pinned Python artifacts. These commands are **not** run by the batch runner:

```bash
export SETUP_ROOT="$HOME/.local/share/my-buddy-matt-essentia"
python3.12 -m venv "$SETUP_ROOT/venv"
"$SETUP_ROOT/venv/bin/python" -m pip install --no-deps \
  'essentia-tensorflow==2.1b6.dev1389' \
  'numpy==1.26.4' \
  'PyYAML==6.0.2' \
  'six==1.17.0'
"$SETUP_ROOT/venv/bin/python" -c \
  'import essentia; from essentia.standard import MusicExtractor, TensorflowPredict2D, TensorflowPredictEffnetDiscogs; print(essentia.__version__)'
```

Download exactly the two model graphs and their two metadata files as a separate explicit action:

```bash
mkdir -p "$SETUP_ROOT/models"
curl --fail --location --proto '=https' --tlsv1.2 \
  --output "$SETUP_ROOT/models/discogs-effnet-bs64-1.pb" \
  'https://essentia.upf.edu/models/feature-extractors/discogs-effnet/discogs-effnet-bs64-1.pb'
curl --fail --location --proto '=https' --tlsv1.2 \
  --output "$SETUP_ROOT/models/discogs-effnet-bs64-1.json" \
  'https://essentia.upf.edu/models/feature-extractors/discogs-effnet/discogs-effnet-bs64-1.json'
curl --fail --location --proto '=https' --tlsv1.2 \
  --output "$SETUP_ROOT/models/mtg_jamendo_genre-discogs-effnet-1.pb" \
  'https://essentia.upf.edu/models/classification-heads/mtg_jamendo_genre/mtg_jamendo_genre-discogs-effnet-1.pb'
curl --fail --location --proto '=https' --tlsv1.2 \
  --output "$SETUP_ROOT/models/mtg_jamendo_genre-discogs-effnet-1.json" \
  'https://essentia.upf.edu/models/classification-heads/mtg_jamendo_genre/mtg_jamendo_genre-discogs-effnet-1.json'
(
  cd "$SETUP_ROOT/models"
  sha256sum -c <<'EOF'
3ed9af50d5367c0b9c795b294b00e7599e4943244f4cbd376869f3bfc87721b1  discogs-effnet-bs64-1.pb
a35003202384735c33154e20264267f9941705218a7b93202b655a1d408d4ff6  discogs-effnet-bs64-1.json
a46f94fd85b03b403d6498a820e3ee652e05a24fc2a344d84545ac36224e698e  mtg_jamendo_genre-discogs-effnet-1.pb
b0ae89110ddbdba5ed3ad375910b1cffc738436fbb4138ac4c2801b48fc5ec59  mtg_jamendo_genre-discogs-effnet-1.json
EOF
)
```

The runner independently repeats these four hash checks at startup and refuses missing or different artifacts. It never downloads a replacement. Model graphs, metadata, wheels, and virtualenvs must remain outside the repository and distributed images. This pilot intentionally emits only the spike-pinned model hashes. If the app's `ENRICHMENT_ALLOWED_EMBEDDING_SHA256` or `ENRICHMENT_ALLOWED_CLASSIFIER_SHA256` is overridden, these sidecars will be rejected unless the pilot's verified artifacts and provenance are deliberately updated too; the runner does not fail open or inherit an app override.

### Offline installation

On a connected machine, explicitly download the wheels; copy the wheel directory and verified model directory to the offline machine by an administrative process of your choice:

```bash
mkdir -p "$SETUP_ROOT/wheels"
"$SETUP_ROOT/venv/bin/python" -m pip download --no-deps \
  --dest "$SETUP_ROOT/wheels" \
  'essentia-tensorflow==2.1b6.dev1389' \
  'numpy==1.26.4' \
  'PyYAML==6.0.2' \
  'six==1.17.0'
```

On the offline CPython 3.12 machine, with those artifacts already present under the same `SETUP_ROOT`:

```bash
python3.12 -m venv "$SETUP_ROOT/venv"
"$SETUP_ROOT/venv/bin/python" -m pip install --no-index --no-deps \
  "$SETUP_ROOT"/wheels/*.whl
```

Verify the wheels against the platform-specific hashes recorded in [SHA256SUMS.txt](research/essentia-spike/SHA256SUMS.txt) and [provenance.json](research/essentia-spike/provenance.json) before installation. Then verify the four model/metadata hashes with the command above. Once setup is complete, analysis without `--import` is fully offline.

## Automatic backfill and explicit Library IDs

With no Album/Track selector, the runner defaults to automatic unscanned mode and implies `--import`. It selects only Tracks with no Enrichment row in Track ID order, using only the current Preferred Media File. Existing rows are skipped even when their source is stale or the scanner's cached hash is null. Automatic mode requires imports and rejects `--force`. `--no-auto-scan` without an explicit selector exits without initializing Essentia. The batch pass is not repeated on a schedule; the container service invokes it once per container start.

For an explicit run, use an existing Album/Track page URL or a read-only SQLite query to choose IDs. For example:

```bash
sqlite3 -readonly /path/to/data/app.db \
  "SELECT id, title FROM albums ORDER BY id;"
sqlite3 -readonly /path/to/data/app.db \
  "SELECT id, title, album_id FROM tracks WHERE album_id = 42 ORDER BY id;"
```

The app and runner must refer to the same Library database and the same underlying Media File bytes. With Docker, `/path/to/data/app.db` and `/path/to/music` below are the host paths mounted as `/data` and `/music:ro` in the container.

## Exact run commands

Run from the repository root. Replace the example paths and IDs with the explicitly selected real values.

### Automatic unscanned backfill (default)

```bash
"$SETUP_ROOT/venv/bin/python" scripts/essentia_batch.py \
  --database /path/to/data/app.db \
  --music-dir /path/to/music \
  --output-dir /path/to/enrichment-output \
  --models-dir "$SETUP_ROOT/models" \
  --base-url http://127.0.0.1:8888
```

No selector and no `--import` flag are required in this mode: automatic unscanned selection implies import. The command performs one pass and exits; it does not watch for later files.

### Analyze one Album (no network)

```bash
"$SETUP_ROOT/venv/bin/python" scripts/essentia_batch.py \
  --database /path/to/data/app.db \
  --music-dir /path/to/music \
  --output-dir /path/to/enrichment-output \
  --models-dir "$SETUP_ROOT/models" \
  --album-id 42
```

### Analyze explicit Track IDs (no network)

```bash
"$SETUP_ROOT/venv/bin/python" scripts/essentia_batch.py \
  --database /path/to/data/app.db \
  --music-dir /path/to/music \
  --output-dir /path/to/enrichment-output \
  --models-dir "$SETUP_ROOT/models" \
  --track-id 101 --track-id 102 --track-id 103
```

`--album-id` and `--track-id` are mutually exclusive. Repeat `--track-id` for multiple Tracks; duplicates are rejected. Unknown IDs and Tracks without a Preferred Media File are structured per-Track failures rather than reasons to analyze a different file.

### Resume and import through the existing app

Start the app separately with its normal configuration, then rerun the **same selection command** with `--import`:

```bash
"$SETUP_ROOT/venv/bin/python" scripts/essentia_batch.py \
  --database /path/to/data/app.db \
  --music-dir /path/to/music \
  --output-dir /path/to/enrichment-output \
  --models-dir "$SETUP_ROOT/models" \
  --album-id 42 \
  --import --base-url http://127.0.0.1:8080
```

For explicit Tracks, use the same `--track-id` arguments as above. A sidecar analyzed by the previous offline command is reused, so adding `--import` does not repeat inference. Each explicit request body has exactly two top-level keys, `media_file_id` and `sidecar`. Automatic startup requests additionally include `require_absent: true` for the transactional no-overwrite check. The following is abbreviated; `sidecar` is the complete generated object, not a filename or wrapper:

```json
{
  "media_file_id": 123,
  "sidecar": {
    "schema_version": "my-buddy-matt/essentia-sidecar-v1"
  }
}
```

The actual `sidecar` contains the complete contract, all 87 scores, source SHA-256/duration, analyzer/runtime versions, both model names/versions/URLs/hashes, and the 1280-value `mean_embedding` arithmetic mean over embedding timestamps. The API independently rechecks the Preferred Media File and source hash and enforces its model allowlist. A successful import returns HTTP 201. The app upserts one active enrichment row per Track and stores the mean embedding as a 5120-byte little-endian float32 BLOB in `track_enrichment.mean_embedding`. SQL `provenance_json` retains only the BLOB byte count and SHA-256 rather than duplicating the raw JSON vector; the persistent resumable sidecar retains the original Enrichment payload. Legacy sidecars with the field missing or null remain importable and store NULL.

### MusicExtractor summary storage

Runner version 3 also calls the local `essentia.standard.MusicExtractor` on the same Preferred Media File. Essentia returns `(summary_pool, frames_pool)`; the runner discards the frames pool without inspecting its descriptors and converts only the summary pool's dot-separated names into nested JSON. A present `music_extractor_summary` must include:

- `lowlevel.mfcc.mean` and `tonal.hpcp.mean` as nonempty numeric arrays;
- `lowlevel.spectral_centroid.mean`, `rhythm.bpm`, and `rhythm.danceability` as finite numbers.

Additional aggregate descriptors are retained. Non-finite numbers and compact, key-sorted UTF-8 JSON over **204,800 bytes (200 KiB)** are rejected by the runner and again by the HTTP importer. Python and Rust can format floating-point exponents differently, and default JSON parsing can shift a value by one floating-point ULP, so each boundary enforces its own serialized byte count rather than assuming cross-language byte or exact-object equality. Conformance tests check descriptor structure and required values with numeric tolerance. Migration `0021` independently enforces valid JSON and the same byte limit in SQLite. The summary is stored once in SQL as compact JSON in `track_enrichment.music_extractor_summary_json`; `provenance_json` retains only the SHA-256 and byte length of the exact Rust-serialized column value rather than duplicating the large payload there. The persistent resumable sidecar separately retains the complete indented summary, so capacity planning must include both copies. It can be queried directly, for example:

```sql
SELECT track_id,
       json_extract(music_extractor_summary_json, '$.rhythm.bpm') AS bpm,
       json_extract(music_extractor_summary_json, '$.lowlevel.spectral_centroid.mean') AS spectral_centroid
FROM track_enrichment
WHERE music_extractor_summary_json IS NOT NULL;
```

Legacy sidecars with `music_extractor_summary` missing or null remain valid and store SQL `NULL`; intentionally importing one over a newer row also clears the earlier summary. A MusicExtractor stage failure produces no importable sidecar. Upgrading the runner does **not** backfill existing Enrichment rows: automatic mode still skips every Track that already has a row, so summary capture applies only to Tracks receiving new Enrichment unless the Host explicitly selects a new Enrichment run. The sidecar runtime records `music_extractor_wall_seconds` and `music_extractor_peak_rss_bytes` separately from genre, low-level, and loudness timings.

Deploy the app with migration `0021` **before** running runner v3 imports. An older importer can accept the unknown optional sidecar field but has no dedicated column in which to store it; because existing rows are skipped by automatic mode, that ordering mistake can strand a summary outside the queryable column. Rolling an old app back against the additive new schema is separate from running runner v3 against an old app.

The historical size fixture and approved single-track ABBA timing run are recorded in [the MusicExtractor measurement report](research/essentia-spike/music-extractor-summary-measurement.md) and its [machine-readable evidence](research/essentia-spike/music-extractor-abba-report.json). The size fixture has 584 descriptors and 106,139 compact bytes, while discarded frames JSON was 116,677,085 bytes. On the same read-only FLAC, median Enrichment wall time was **9.972950 s for runner v2** and **18.677146 s for v3**, a **+8.704196 s / +87.278042%** delta. Both v3 runs returned `ok` with 584 descriptors and unchanged source hashes. Two runs per version on one Track do not justify a Library-wide extrapolation, and no whole-Library run was performed. Because the driver exceeded 10 seconds, the linked evidence records the historical explicit maintainer approval and original data-impact rationale. The [persistent-footprint audit correction](research/essentia-spike/music-extractor-summary-measurement.md#persistent-footprint-audit-correction) supersedes the original 6.2 GB estimate: applying the fixture sizes uniformly to the compact SQL copy plus indented resumable sidecar gives a **scenario estimate** of approximately 15.61 GB decimal across 59,931 Tracks, not a measured Library minimum, before other data and overhead. No whole-Library Enrichment run is authorized by that correction.

### Resume, retry, and force behavior

- Repeating a command reuses a sidecar only when Track ID, Preferred Media File ID/path, current source SHA-256, sidecar bytes, and analyzer/model/runtime fingerprint all match the atomic `batch-state.json` entry. State is also bound to the absolute Library database and Music folder paths; use a separate output directory for each Library rather than moving one state file between Instances.
- Analysis state is saved before HTTP. If a run stops after analysis or an import fails, the next run retries the import without repeating inference.
- If a run stops after the app commits but before local state records that commit, the next run can repeat the POST; the existing Track-level upsert makes that safe.
- A tampered/mismatched sidecar is not reused. A source that changes during analysis or before import is rejected. A Preferred Media File change is rejected as stale; rerun to analyze the new preferred source explicitly.
- `--force` deliberately reanalyzes and, with `--import`, reimports even when valid resume state exists.
- `ok` and `partial` sidecars can be imported. A partial sidecar retains structured stage errors and null unavailable descriptors. Genre or MusicExtractor summary failure produces no importable sidecar. One Track's failure does not abort the remaining Tracks.

## Outputs and exit status

The output directory contains:

- `track-<TrackID>-media-<MediaFileID>-<sourceSHA256>.essentia.json`: atomically replaced sidecars, keyed by source content rather than only a mutable path;
- `batch-state.json`: atomically updated resume/import state after each Track;
- `batch-report.json` (or `--report PATH`): structured selection, per-Track source/analysis/import results, warnings, errors, and summary counts.

Temporary siblings are flushed and renamed with `os.replace`; successful runs leave no temporary sidecars. Old sidecars for previous source hashes are retained for provenance.

Exit status is `0` when every selected Track completed (including valid reuse), `1` when one or more per-Track analysis/import failures occurred, and `2` for command-line, setup, database-selection, or output-configuration failures. Inspect the structured report before retrying.

## Tests without Essentia

```bash
python3 -m py_compile scripts/essentia_batch.py tests/test_essentia_batch.py
python3 -m unittest discover -s tests -p 'test_*.py' -v
```

The fake-Essentia suite covers Album and explicit-Track selection, Preferred Media File choice, exact HTTP import payloads, idempotent resume, import retry without repeating inference, forced reruns, tampered/source-hash mismatch, source changes during Enrichment, preference changes, partial sidecars, and isolated per-Track failures. MusicExtractor tests use the recorded Pool contract, prove that the frames pool is never read, and cover required paths, legacy missing/null data, non-finite values, and the 200 KiB bound. The suite also verifies read-only SQLite behavior and that Media File bytes and the lookup database remain unchanged. When the optional `jsonschema` package is available, a generated sidecar is additionally validated against `docs/research/essentia-spike/sidecar-schema.json`; without it, that one test skips and the rest still run with the standard library alone. These tests do not prove real model runtime compatibility or recommendation quality; additional real pinned-model runs remain separate explicit validation steps.
