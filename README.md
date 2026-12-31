# my-buddy-matt

Media streaming and recommendation project.

## Container image

The app ships as a single self-contained container (Rust + axum + SQLite, with
embedded templates and static assets). Images are published to GitHub Container
Registry for `linux/amd64` and `linux/arm64`:

```sh
docker pull ghcr.io/loomybunny/my-buddy-matt:latest
```

### Run with Docker

Mount your music folder read-only at `/music`, a writable data directory at
`/data`, and the pinned Essentia runtime at `/opt/essentia:ro`. The runtime
directory contains `venv/lib/python3.12/site-packages/` and `models/`; only
those files are mounted, never host `/usr`, `/lib`, or `/lib64`. The app never
writes to the music folder and makes no outbound network calls unless you
explicitly request the one-Album MusicBrainz pilot (search, verification,
refresh, or supplementary raw caching). Ordinary scans, Enrichment, browsing,
and Mixes remain offline.

```sh
docker run --rm \
  --name my-buddy-matt \
  -p 8080:8080 \
  -v /path/to/your/music:/music:ro \
  -v my-buddy-matt-data:/data \
  -v /path/to/essentia-runtime:/opt/essentia:ro \
  ghcr.io/loomybunny/my-buddy-matt:latest
```

Open <http://localhost:8080>. The data volume holds the SQLite database
(`app.db`) and resumable Enrichment output under `enrichment/`, so the default
Host User, later data, and interrupted imports survive container restarts. Set
`ENRICHMENT_ENABLED=0` (or create `/data/enrichment/opt-out`) to run only the app.

### Run with Docker Compose

Edit `docker-compose.yml` so `./music` points at your music folder and set
`ESSENTIA_RUNTIME_DIR` to the pinned runtime directory, then:

```sh
docker compose up -d
```

### Configuration

| Environment variable | Default  | Purpose                                         |
| -------------------- | -------- | ----------------------------------------------- |
| `MUSIC_DIR`          | `/music` | Read-only folder containing the Library's files |
| `DATA_DIR`           | `/data`  | Writable folder for the SQLite database         |
| `PORT`               | `8080`   | HTTP listen port (publish the same port on the host) |
| `ENRICHMENT_ENABLED` | `1`      | Start one same-container Essentia pass after the initial Library scan; `0` disables it |
| `ENRICHMENT_POLL_SECONDS` | `1` | Interval used while waiting for app health and the current initial Library scan |
| `SCAN_EVENT_DEBOUNCE_MS` | `250` | Quiet period used to coalesce filesystem events before a Library reconciliation |
| `SCAN_RECONCILE_INTERVAL_SECS` | `300` | Interval between periodic Library reconciliation requests, including when filesystem events are unavailable |
| `MUSICBRAINZ_BASE_URL` | `https://musicbrainz.org/ws/2` | WS/2 root used only by explicit pilot actions |
| `MUSICBRAINZ_CURL`   | `curl`   | curl executable used for production HTTPS transport |
| `EXPECTED_AUTHORITIES` | loopback addresses with the configured `PORT` | Comma-separated `host[:port]` allowlist required on MusicBrainz POST Origin and Host; set your public Instance authority explicitly |
| `MIX_SIZE`           | `25`     | Target Tracks per Mix candidate (filled with any available tracks if eligible tracks are fewer) |
| `MIX_GENRE_WEIGHT`   | `0.45`   | Genre affinity weight in Mix ranking            |
| `MIX_HISTORY_WEIGHT` | `0.35`   | Local listening history weight                  |
| `MIX_SONIC_WEIGHT`   | `0.15`   | Sonic transition weight                         |
| `MIX_EMBEDDING_WEIGHT` | `0.0`  | Mean-embedding cosine similarity weight (opt-in) |
| `MIX_SUMMARY_WEIGHT` | `0.0` | MusicExtractor summary-feature similarity weight (opt-in) |
| `MIX_SUMMARY_MFCC_WEIGHT` | `0.25` | MFCC timbre sub-signal weight within summary similarity |
| `MIX_SUMMARY_CHROMA_WEIGHT` | `0.25` | Chroma/HPCP harmonic sub-signal weight within summary similarity |
| `MIX_SUMMARY_SPECTRAL_WEIGHT` | `0.25` | Spectral brightness sub-signal weight within summary similarity |
| `MIX_SUMMARY_RHYTHM_WEIGHT` | `0.25` | Rhythm (BPM/danceability) sub-signal weight within summary similarity |
| `MIX_DIVERSITY_WEIGHT` | `0.05` | Adjacent Artist/Album penalty weight          |
| `MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE` | `256` | Tracks per persistent Up Next scoring, ordering, and anchor batch |
| `MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT` | `25` | Maximum prepared candidates stored per Track |
| `MY_BUDDY_MATT_TEST_UP_NEXT_DELAY_MS` | `0` | Test delay between Up Next batches |
| `MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR` | unset | Test gate directory for restart/resume synchronization |
| `ENRICHMENT_ALLOWED_EMBEDDING_SHA256` | pinned spike model | Override the accepted Essentia embedding extractor hash |
| `ENRICHMENT_ALLOWED_CLASSIFIER_SHA256` | pinned spike model | Override the accepted Essentia genre classifier hash |

### Library scanning

The scanner reconciles all existing Media Files at startup and keeps a recursive
filesystem watcher alive for as long as the HTTP server runs. Creates, content or
Tag changes, renames, and removals trigger the same transactional scan lifecycle as
the manual `/rescan` action. Event bursts are coalesced, and events arriving during
a scan cause one follow-up reconciliation rather than overlapping Library scans.
If the configured Music folder is absent at startup, its parent is watched until
the folder appears. A periodic reconciliation also runs every
`SCAN_RECONCILE_INTERVAL_SECS`, covering missed events and network mounts such as
NFS where changes made by remote clients may not emit local filesystem
notifications. Scanner initialization runs alongside the HTTP server so recursive
watcher setup on a large network Library does not block health checks or browsing.

Scan completion covers Library discovery and Metadata only. It is **not** an
Enrichment clean flag and must not gate or disable discovery and Metadata
updates. When enabled, the separate Enrichment service waits for the current
container's initial Library scan before selecting work.

### Daily Mixes and Enrichment

The app generates four daily Mix candidates from local listening history and embedded genres: Popular 30, Popular 90, Deep Cuts, and Discovery. Candidates are ephemeral — nothing is saved until you play a Track, which saves an immutable Mix snapshot. Track and Mix pages include persistent Like, Dislike, Not interested, and Exclude Artist controls; feedback changes future Mix and Up Next candidates without altering saved Mixes or listening history, and HTMX submission preserves the active Playback Session.

Optional sonic Enrichment (BPM, key, energy, loudness, genre scores) is imported through `POST /api/enrichment/import`; only pinned model hashes are accepted. The container entrypoint supervises the app and one Essentia subprocess **in the same container**. After the initial Library scan, automatic mode imports Enrichment only for Tracks with no Enrichment row—current or stale rows are both skipped—and then exits without a restart loop. Later container starts repeat that selection, while persistent sidecars resume interrupted imports without repeating inference. Automatic imports use a transactional `require_absent` check so a competing importer cannot be overwritten. Explicit Album/Track runs remain available for deliberate repeat Enrichment imports. See `docs/adr/0013-container-startup-essentia-enrichment.md` and `docs/essentia-batch.md`. The offline `/metadata` page opens with a concise issue summary; `issue` or `after` explicitly reveals coverage/provenance tables and bounded Track Metadata rows without making network requests.

When `MIX_EMBEDDING_WEIGHT` is positive, anchored Mix and stateless local recommendation scoring adds mean-embedding cosine similarity, scaled from `[-1, 1]` to `[0, 1]`. Only vectors with identical, non-empty `models.embedding.sha256` provenance are compared. Missing, zero, or invalid embeddings and unknown or mismatched model identities receive a neutral `0.5` and never exclude a Track. The default weight `0.0` preserves the existing scoring, Mix selection/weights JSON, and ordering, and does not read embedding BLOBs or model provenance.

When `MIX_SUMMARY_WEIGHT` is positive, scoring also adds interpretable summary-feature similarity from the MusicExtractor summary: MFCC mean Euclidean distance (timbre), HPCP cosine similarity (harmonic relatedness), spectral centroid/rolloff difference (brightness), and BPM/danceability difference (rhythm). Each sub-signal has its own configurable weight (`MIX_SUMMARY_MFCC_WEIGHT`, `MIX_SUMMARY_CHROMA_WEIGHT`, `MIX_SUMMARY_SPECTRAL_WEIGHT`, `MIX_SUMMARY_RHYTHM_WEIGHT`; defaults `0.25` each) and missing data receives a neutral `0.5` per sub-signal, never exclusion. The default `MIX_SUMMARY_WEIGHT=0.0` preserves existing behavior exactly and does not read summary JSON.

The supplied `docker-compose.yml` forwards every `MIX_*` variable from the environment or Compose `.env` file, so the documented opt-in configuration also works through the standard deployment path.

These opt-in signals retain the greedy full-Library stateless ordering, whose comparison cost grows with the square of the candidate count and the 1280 vector dimensions. Evaluate them on a disposable Library copy before enabling them for a large Library. Prepared Up Next base lists do not use these request-specific anchored transitions.

### Playback and recommendation contracts

Playback Sessions, idempotent Full Listens, Mix Candidate saving, cursor-paginated Recent queries, listening aggregates, persistent prepared Up Next reads, and the stateless local recommendation endpoint are specified in [docs/playback-api.md](docs/playback-api.md). The active Playback Queue remains client-held; prepared lists and recommendations use local Library, Full Listen, Metadata, and Enrichment data without outbound calls.

**Recent is flat by default:** `/recent` and the dashboard's five-Track **Continue Listening** preview show individual Full Listens newest first with Artist/Album and Manual start/Autoplay/Mix context. `/recent?view=sessions` is the optional grouped representation, with Sessions ordered by their latest Full Listen and qualifying Tracks grouped under the original manual selection. This presentation choice does not change Session-scoped attribution or persistence; the dated amendment is in [ADR-0007](docs/adr/0007-session-scoped-full-listens-and-fixed-auto-play.md).

### Search, browse, artwork, and Host tools

Global Search is submit-based, with up to six repeated Best Matches, direct matches before Artist-expanded results, exact/prefix/substring ordering, and independent 25-item Artist/Album/Track pages. Matching uses literal `%`/`_` characters and SQLite's ASCII-oriented `lower()` behavior; it does not claim full Unicode casefolding. Artists and Albums browse have independent server-side `q`/`page` filtering, and Albums browse matches titles only. See [docs/search-library.md](docs/search-library.md).

Same-origin Artist/Album/Track artwork endpoints read conventional sidecars and embedded pictures from the configured Library without outbound requests or artwork persistence. Raster MIME is validated from bytes, paths must remain beneath the Music root, and missing/malformed/failed images retain deterministic SVG placeholders. Display corrections never become file lookup keys. See [docs/artwork.md](docs/artwork.md) for aggregate budgets, overload behavior, and the accepted trusted-local-writer containment risk.

The secondary **Host tools & settings** destination groups Metadata, MusicBrainz, and Credits. Bare `/metadata` skips detail queries; advanced evidence remains explicitly available. MusicBrainz actions remain offline until pressed, and Purge requires both the native confirmation checkbox and independent server-side `confirmation=purge` validation. See [docs/host-tools-ui.md](docs/host-tools-ui.md).

### Read-only MusicBrainz/Picard pilot

The optional pilot imports ID3/Vorbis identifiers as advisory evidence, reports an offline one-Album baseline, and requires explicit User actions for candidate search, exact verification, refresh, purge, or supplementary raw caching. It preserves Track Identity, Full Listens, Playback Sessions, Mix Plays, Mix ranking, and Media Files. See [docs/musicbrainz-api.md](docs/musicbrainz-api.md) for routes, throttling, versioned cache isolation, license provenance, and Credits.

## Development

Requires Rust (the container build uses `rust:1.88-bookworm`).

```sh
cargo test
```

The optional Essentia batch runner’s tests use a fake analyzer and do not require Essentia or model downloads:

```sh
python3 -m unittest discover -s tests -p 'test_*.py' -v
```

Integration tests in `tests/app_shell.rs` boot the real binary against temporary
music and data directories and exercise it through HTTP. `tests/musicbrainz_pilot.rs`
boots the real router with injected mock MusicBrainz transports and a fake clock;
its format, throttling, retry, versioned-cache, licensing, and offline tests make
no real outbound provider calls. Focused exhaustion-refill coverage uses real
scanned fixture Libraries and disposable databases under `/tmp/opencode`:

```sh
cargo test --locked --test up_next_refill
cargo test --locked --test app_shell genre_continuation_
```

The prepared-Up-Next acceptance test also builds the documented production shape
(58,566 logical Tracks and 118,478 Media Files) from real tagged fixtures, then
uses the default 25-candidate limit. It is ignored during routine test runs to
avoid resource contention and needs temporary disk space. It builds 200 verified tagged templates and patches fixed-width titles, uses 256-file scan batches, the default 256-Track Up Next batches, and inexpensive status polling, but still parses every Media File and checks the exact production counts. The release command also avoids debug-binary overhead:

```sh
cargo test --release --locked --test app_shell prepared_up_next_processes_production_scale_library_in_bounded_batches -- --ignored --exact --nocapture
```

### Player browser smoke test

With Firefox, geckodriver, ffmpeg, and Node.js 22+ installed, the optional
browser check exercises the real player and binary against temporary
fixture-derived Ogg audio. It uses no npm packages:

```sh
cargo build --locked
node scripts/player-album-advance-browser-test.mjs
node scripts/player-up-next-browser-test.mjs
node scripts/player-up-next-refill-browser-test.mjs
UP_NEXT_REFILL_REAL_ROUTE=1 node scripts/player-up-next-refill-browser-test.mjs
node scripts/player-status-browser-test.mjs
node scripts/player-full-listen-browser-test.mjs
```

The Album-advance suite selects the middle of three Album Tracks and verifies the
selected-to-end Queue, automatic next-Track playback, same-Session normalized-
metadata-genre continuation after the Album boundary, prefetch, clean exhaustion
without prepared Up Next, and unchanged Track-detail selection. A separate
52-start scenario proves actual rolling 50-Track eviction and subsequent reuse,
including fresh Track Playback IDs and exact exclusion payloads. Its fixtures
also prove that different-genre Tracks are not matched.
The prepared-Up-Next suite uses a local observing proxy to prove synchronous
selected-Track playback, real prepared Queue ordering/filtering for every
player control, immediate missing/stale fallback, no click-path ranking, and
unchanged Full Listen/Recent behavior. The focused refill suite holds and
releases local refill responses to prove no pre-exhaustion work, one shared
append-only refill per Session, cancellation, and visible non-retrying failure.
Its `UP_NEXT_REFILL_REAL_ROUTE=1` mode forwards refill requests to the real HTTP
route and verifies the persisted batch while retaining the player assertions.
`tests/up_next_refill.rs` covers the transactional service/handler, restart
reuse, and history preservation. The focused Full Listen suite explicitly
forces stale prepared reads to verify accumulated listening, identical-retry
idempotency, context-only Album/Mix/Track fallback Queues, explicit skips,
exhaustion, and Session lifetime boundaries.

Set `BIN`, `FIREFOX` (an absolute executable path), `GECKODRIVER`, or `FFMPEG`
to override the default tool locations.

See [Persistence and deployment](docs/persistence-deployment.md) for the standard
direct development-update procedure and its short, direct verification checks.
The long persistence rehearsal is optional only for explicitly approved high-risk
schema/persistence changes. Checks over 10 seconds require maintainer approval
and a large, direct impact; they are not routine deployment gates.

See [Container build caching](docs/container-builds.md) for fast incremental
Docker builds, optional BuildKit cache mounts, and the repeatable cache
verification workflow.

### Container smoke test

Builds the image and verifies the empty-library page, the read-only music mount,
and persistence of the default Host User across a container restart:

```sh
./scripts/container-smoke-test.sh
```

To test an already-pulled image instead of rebuilding:

```sh
SKIP_BUILD=1 IMAGE=ghcr.io/loomybunny/my-buddy-matt:latest ./scripts/container-smoke-test.sh
```

### Browser smoke test

With Firefox, geckodriver, and ffmpeg installed, this boots the real app and checks the
persistent volume/mute controls in headless Firefox. It covers Candidate saving
and local Queue playback, keyboard input, native volume events, narrow layouts,
compact player Details and open-Up-Next clearance, HTMX Session preservation,
full-reload Session destruction with volume
persistence, invalid or blocked browser storage, and verification that volume
changes do not request the audio again or modify Media Files. The debug binary
is rebuilt automatically so embedded assets are current; set `SKIP_BUILD=1` to
reuse an existing build.

```sh
python3 scripts/browser-smoke-test.py
```

Set `BIN=/path/to/my-buddy-matt` to test a different binary and `FFMPEG` to
override the executable used to create the disposable 60-second FLAC fixture.

### Artist browser acceptance test

With Firefox, geckodriver, and ffmpeg installed, this focused check boots the
real binary with temporary fixture-derived Ogg audio and uses headless Firefox
through WebDriver. It submits matching, nonmatching, and blank Artist queries,
checks keyboard focus and the conditional empty state, follows repeated HTMX
navigations, and verifies Daily Artists stability, restart determinism, rescan recomputation,
and unchanged SQLite schema. It uses only Python's standard library:

```sh
python3 scripts/artist-browser-test.py
```

The debug binary is rebuilt automatically so embedded assets are current. Set
`SKIP_BUILD=1` to reuse it, or set `BIN`, `FIREFOX`, `GECKODRIVER`, or `FFMPEG`
to override tool locations.

### Recent browser acceptance test

With Firefox, geckodriver, and ffmpeg installed, this focused check boots the
real binary and verifies track-centric, reverse-chronological Full Listens on
`/recent` and the dashboard, plus optional Session grouping at
`/recent?view=sessions`. It checks exact ordered Full Listen IDs/timestamps
(including ties), Artist/context and localized timestamps, manual
Track/Album/Mix grouping, starting-Track/autoplay attribution, keyboard-
expandable Full Listen details, post-context grouping, empty states, dashboard
limits and links, HTMX keyset pagination beyond 100 Sessions, responsive
layouts, and exact-zero volume persistence. Mix pages are checked for the four-card picker
and absence of embedded Recent history. A real Album playback explicitly skips
its starting Track before a later auto-played Track earns a Full Listen; the
test verifies that only the later Track is stored and rendered, with no Track
Skip or raw Play Event row.
It uses only Python's standard library:

```sh
python3 scripts/recent-browser-test.py
```

The debug binary is rebuilt automatically so embedded assets are current. Set
`SKIP_BUILD=1` to reuse it, or set `BIN`, `FIREFOX`, `GECKODRIVER`, or `FFMPEG`
to override tool locations.
