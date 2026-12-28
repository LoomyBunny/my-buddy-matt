# Repeatable local Essentia batch pilot

`scripts/essentia_batch.py` is an optional, user-initiated host tool. It analyzes **one explicitly selected Album** or **one or more explicit Track IDs** from a real Library, using only each Track's current **Preferred Media File**. It writes versioned sidecars and resumable state outside the Music folder, then optionally imports them through the existing `POST /api/enrichment/import` route.

This is a local evaluation pilot, not an automatic enrichment service. Picard/MusicBrainz identity work is separate and is never called by this tool.

## Safety and offline behavior

- The Library SQLite database is opened with SQLite `mode=ro` and `PRAGMA query_only=ON`.
- Media Files are opened read-only for SHA-256 and analysis. The runner never tags, moves, normalizes, or otherwise writes them. The output directory must be outside the Music folder.
- The runner contains no downloader, crawler, scheduler, or background mode. It never contacts AcousticBrainz or MusicBrainz. Model URLs in sidecars are provenance strings, not requests.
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
  'import essentia, essentia_tensorflow; from essentia.standard import TensorflowPredict2D, TensorflowPredictEffnetDiscogs; print(essentia.__version__)'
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

## Select real Library IDs

Use an existing Album/Track page URL or a read-only SQLite query to choose IDs; there is deliberately no whole-Library or fuzzy-selection mode. For example:

```bash
sqlite3 -readonly /path/to/data/app.db \
  "SELECT id, title FROM albums ORDER BY id;"
sqlite3 -readonly /path/to/data/app.db \
  "SELECT id, title, album_id FROM tracks WHERE album_id = 42 ORDER BY id;"
```

The app and runner must refer to the same Library database and the same underlying Media File bytes. With Docker, `/path/to/data/app.db` and `/path/to/music` below are the host paths mounted as `/data` and `/music:ro` in the container.

## Exact run commands

Run from the repository root. Replace the example paths and IDs with the explicitly selected real values.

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

For explicit Tracks, use the same `--track-id` arguments as above. A sidecar analyzed by the previous offline command is reused, so adding `--import` does not repeat inference. Each request body has exactly two top-level keys, `media_file_id` and `sidecar`. The following is abbreviated; `sidecar` is the complete generated object, not a filename or wrapper:

```json
{
  "media_file_id": 123,
  "sidecar": {
    "schema_version": "my-buddy-matt/essentia-sidecar-v1"
  }
}
```

The actual `sidecar` contains the complete contract, all 87 scores, source SHA-256/duration, analyzer/runtime versions, and both model names/versions/URLs/hashes. The API independently rechecks the Preferred Media File and source hash and enforces its model allowlist. A successful import returns HTTP 201. The app upserts one active enrichment row per Track.

### Resume, retry, and force behavior

- Repeating a command reuses a sidecar only when Track ID, Preferred Media File ID/path, current source SHA-256, sidecar bytes, and analyzer/model/runtime fingerprint all match the atomic `batch-state.json` entry. State is also bound to the absolute Library database and Music folder paths; use a separate output directory for each Library rather than moving one state file between Instances.
- Analysis state is saved before HTTP. If a run stops after analysis or an import fails, the next run retries the import without repeating inference.
- If a run stops after the app commits but before local state records that commit, the next run can repeat the POST; the existing Track-level upsert makes that safe.
- A tampered/mismatched sidecar is not reused. A source that changes during analysis or before import is rejected. A Preferred Media File change is rejected as stale; rerun to analyze the new preferred source explicitly.
- `--force` deliberately reanalyzes and, with `--import`, reimports even when valid resume state exists.
- `ok` and `partial` sidecars can be imported. A partial sidecar retains structured stage errors and null unavailable descriptors. Genre failure produces no importable sidecar. One Track's failure does not abort the remaining Tracks.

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

The fake-analyzer suite covers Album and explicit-Track selection, Preferred Media File choice, exact HTTP import payloads, idempotent resume, import retry without reanalysis, forced reruns, tampered/source-hash mismatch, mid-analysis source changes, preference changes, partial sidecars, and isolated per-Track failures. It also verifies read-only SQLite behavior and that Media File bytes and the lookup database remain unchanged. When the optional `jsonschema` package is available, a generated sidecar is additionally validated against `docs/research/essentia-spike/sidecar-schema.json`; without it, that one test skips and the rest still run with the standard library alone. These tests do not prove real model runtime compatibility or recommendation quality; a real pinned-model run remains a separate explicit validation step.
