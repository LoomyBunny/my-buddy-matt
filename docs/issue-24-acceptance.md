# Issue #24 — large-Library integrated acceptance plan and harness

## Status and hard gates

- Planning base: `3ccf52b` (A, C, and E integrated).
- A's prepared-player contract is merged at `c4944e1` / merge `a399f25`.
- **G/#22 refill and B/#23 persistence are not integrated. Their interfaces are not final.**
- **The final #24 acceptance gate has NOT been run. No production-scale result, independent review result, backup result, or deployment result is claimed here.**
- **Deployment is BLOCKED** until A+G+B are integrated, B's persistence gate passes, focused independent **pre-deployment-scoped** Standards and Spec reviews are clean, and the maintainer explicitly authorizes deployment. Independent post-deployment Spec verification is then required before issue closure.
- The helpers in this branch refuse the live review port `8888`, remote or hostname-based HTTP targets/redirects (only literal `127.0.0.1` is accepted), non-local/multi-slash/backslash navigation paths, output-parent symlink escapes, and paths outside `/tmp/opencode`. Do not weaken those guards on this planning branch. Authorized live-deployment evidence must use the eventual B/deployment procedure, not this disposable harness.

No live container, live DB/volume, or real Music Library is needed to develop or smoke-test this harness. Do not run a whole-Library Essentia job, download models, or generate automatic provider traffic.

## Contracts and existing coverage to preserve

Read these before executing or reviewing the gate:

- `HANDOFF.md`, `GLOSSARY.md`, and `docs/agents/domain.md`.
- ADR-0001 (read-only Media Files), ADR-0004 (no automatic outbound calls), ADR-0007 (Session-scoped Full Listens and fixed Queue), and ADR-0009 (persistent prepared Up Next).
- `docs/playback-api.md`, especially the fixed client-held Queue procedure at lines 269–277.
- Issue #24 and the stated G/#22 and B/#23 contracts.
- `tests/app_shell.rs`: the ignored `prepared_up_next_processes_production_scale_library_in_bounded_batches` test builds 58,566 logical Tracks and 118,478 Media Files through real Tag scanning with candidate limit 25 and batch size 256. The deterministic restart tests cover scoring, global-order, and anchor cursors on small fixtures.
- `scripts/player-up-next-browser-test.mjs`: merged A coverage for synchronous selected audio, every player control, stable filtering, missing/stale fallback, no stateless recommendation request or pre-G refill, and unchanged Full Listen/Recent behavior.
- The Recent, Artist, player-status, Full Listen, browser-smoke, container-smoke, and container-build verification scripts listed below.

The new harness adds integrated measurement and evidence; it does not replace those suites.

## Files added by I-plan

- `scripts/issue24_acceptance.py`: unique synthetic fixtures, loopback-only readiness/rescan/page captures, content-hash Music verification, disposable SQLite consistent copies, logical DB snapshots, comparisons, and PENDING evidence templates.
- `scripts/issue-24-browser-scenario.mjs`: real Firefox/WebDriver click timing against an already prepared disposable Instance. Valid and stale/held fallback samples are separate. It checks real audio progress and media state, synchronous selected `src`/`load`/`play`, raw prepared candidates/provenance, Queue order, Session/audio continuity, request counts, unchanged preparation status/provenance, per-document browser-origin outbound resources, and a separate `DECODE_ONLY=1` full-candidate decode mode that skips all click loops.
- `scripts/issue24_browser_utils.mjs`: pure large-count, prepared-list/provenance, and Queue validators shared with Node tests.
- `tests/test_issue24_acceptance.py`: disposable unit/smoke tests for the Python helper.
- `tests/test_issue24_browser_scenario.mjs`: Node tests for large counts, raw prepared-list rejection, live-port/symlink/redirect guards, and validator behavior.
- `docs/issue-24-review-template.md`: separate independent Standards and Spec review requests and result templates.
- `docs/issue-24-deployment-template.md`: blocked backup/rollback/deployment evidence template.

`consistent-copy` uses SQLite's online backup API only to make a disposable evidence copy. **It is not B's versioned deployment backup, restore drill, rollback path, or compatibility floor.**

## Acceptance matrix

Every row starts **PENDING** for the final gate. A small functional smoke is not evidence for a large-Library row.

| ID | Required procedure and pass evidence | Current boundary |
|---|---|---|
| LIB-01 | On a disposable synthetic Library of exactly 58,566 Tracks / 118,478 Media Files, record real Tag scan and preparation status: `completed`, all total/scored/completed counts equal 58,566, `order_ready=true`, candidate limit 25, batch size 256. Sample first/middle/last anchors; each large ready list has exactly 25 unique candidates, excludes its anchor, has current provenance including `input_fingerprint`, and every candidate is fetched and fully decoded in Firefox with duration/sample-rate/channel evidence. Save `wait-ready.json`, Library HTML, status, and prepared responses. | Harness ready; large run PENDING. The separate ignored Rust test must also pass. |
| CLICK-V | Measure real Track-detail and dedicated-Album clicks with valid prepared data. Selected audio starts synchronously before the one prepared read; context order is preserved; candidates append stably without duplicates or current-Track restart. Record per-sample click→`playing` and click→second distinct advancing `timeupdate`, median/p95/max, raw requests, Queue/Session IDs, and prepared responses. Repeat for first/middle/last anchors with at least three samples per scenario. | Browser scenario ready; large measurements and maintainer thresholds PENDING. Candidate, saved-Mix Track, dedicated Mix, Replay, and other controls remain covered by A's suite. |
| CLICK-Z | For CLICK-V prove zero ranking/recommendation work using all three evidence layers: (1) no `POST /api/recommendations/local`, no raw Play Event request, no pre-exhaustion refill/preparation API, and exactly one prepared GET after selected play; (2) `/api/up-next/status`, cursors, input revision, and prepared responses remain unchanged, with an immediate pre/post-click full logical DB/schema comparison before any rescan/restart; (3) independent Spec review traces the prepared-read call graph and confirms it performs stored-row SELECTs and no ranker/recommendation construction. The DB comparison cannot exclude transient work later discarded, so the call-graph trace remains essential. | Network/status checks implemented. Call-graph review and large DB comparisons PENDING. Browser network logs alone are not sufficient proof. |
| CLICK-F | Measure immediate fallback separately from valid clicks. Inject stale responses without delay and hold one stale response per context to prove audio/context starts while the read is outstanding. After release, only the original Track or Album context remains; Session, current audio, and order do not change. Record response-to-fallback and click-to-fallback separately, including any intentional hold. | Stale/held Track and Album scenario ready; large measurements PENDING. A's existing suite covers missing/stale Track, Album, and Mix fallback. |
| SCAN-01 | Capture initial scan, then an unchanged manual `POST /rescan`. HTTP remains available; scan and preparation complete; scanner generation and prepared responses/`prepared_at` are reused byte-for-byte when inputs are unchanged. Record actual reused counts rather than assuming them. | Guarded `rescan` capture ready; large run PENDING. |
| RESTART-01 | Stop/restart with the same disposable data directory and unchanged read-only Music. Completed work is reused without changed generation, prepared responses, or provenance. Then run separate gated large runs for scoring, global-order, and anchor interruption: record the durable cursor before stopping, prove the next process resumes after it without duplicating completed batches, release remaining gates, and compare final lists. Use fresh workspaces for independent phase interruptions. | Existing small deterministic Rust tests plus runbook below; large interruptions PENDING. |
| REFILL-01 | After G is merged: prove no work before exhaustion; one shared idempotent refill per Session under repeated events/retries; deterministic append-only exclusion of all Session Tracks; no current-Track/Queue reorder; cancellation on new selection/reload; restart-safe provenance/reuse; visible failure without loops; preserved history; no outbound requests. | **PENDING_G. Do not invent routes, DOM states, or persistence fields.** Exact inputs are listed below. |
| CONT-01 | After B is merged: recreate a disposable container with the same explicitly named volume and read-only Music mount. Prove the same DB identity/logical content, Full Listens/Sessions/Mixes/Enrichment, prepared lists/provenance, and valid-work reuse. Record old/new container IDs, volume ID, image/binary hashes, migration version, and health/scan status. | **PENDING_B. No live volume or container may be used for development.** |
| SUITE-01 | Complete Rust tests including the explicit ignored production-scale test, formatting, Clippy with warnings denied, Python tests, and every Firefox/container suite listed below. Save raw logs, versions, commit, durations, and exit codes. Run timing-sensitive steps sequentially on an uncontended host. | PENDING for the integrated candidate. |
| REVIEW-01 | Two focused independent **pre-deployment** reviews, Standards and Spec, use `docs/issue-24-review-template.md` after A+G+B and all pre-deployment evidence exist. Deployment-only criteria remain explicitly PENDING and do not prevent a scoped pre-deployment result. Every blocker has a resolution commit and re-review evidence. After authorized deployment, a separate independent post-deployment Spec verification records the actual deployment evidence before #24 closes. | PENDING; no review has been fabricated or implied. |
| SAVE-01 | B supplies a consistent versioned backup, immutable hash/manifest, restore drill, rollback drill, old-binary compatibility floor, and protected-table policy. Compare the same DB and prepared lists before/after deployment using consistent copies and explicit allowed migration differences. | **PENDING_B and maintainer authorization.** |
| DEPLOY-01 | Only after explicit authorization: deploy the exact reviewed image to the authorized review Instance without replacing its DB; record image ID/digest, embedded binary SHA-256, health, scan, persistence, same prepared lists, and review-page captures. | **BLOCKED. See `docs/issue-24-deployment-template.md`.** |
| OFFLINE-01 | Run the candidate in a maintainer-approved network sandbox that permits only the required loopback/disposable traffic and denies outbound provider/model traffic. Capture server/network-namespace evidence and process lists before/during/after; show no background MusicBrainz worker and no automatic outbound request. Per-document resource timing covers observed documents only; non-resource browser traffic and server traffic still require the sandbox. | **PENDING external sandbox/process evidence.** No outbound test is run by this planning branch. |

## Measurement rules

1. Use synthetic, uniquely named workspaces under `/tmp/opencode`; never the real Music Library. The new fixture generator creates real tagged 8-second FLAC Media Files and alternate encodings using the same fixed-width FLAC-metadata approach as the existing Rust acceptance test (no Ogg page bytes are patched without a CRC update). It records SHA-256 for every file and makes Music read-only. Tests run `ffprobe` over every tiny fixture and fully decode a primary file; final acceptance additionally requires the real scanner to parse every Media File and Firefox to decode the selected audio. The separate Rust production-scale test retains its own production-shaped FLAC fixture.
2. “Comparable” means the documented 58,566 logical Tracks / 118,478 Media Files shape and default preparation limits, not a claim about the real collection's codec distribution, history, Enrichment, or audio content.
3. A WebDriver poll is not the latency measurement. The browser records `performance.now()` at the real click, native `play` call, `playing`, second distinct advancing `timeupdate`, and observed prepared/fallback state. At those media events it also records and asserts both positive time deltas plus actual previous/current positions, media identity, duration, playback/default rate, volume, and mute state. Seek events are recorded, reset delta tracking, and invalidate the sample; native `play` and both deltas must use the selected audio URL, start at position zero, and remain at seek generation zero. **Click-to-audio is click→second distinct advancing `timeupdate`; click→`playing` is reported separately.** Audio is silent but really decoded and advancing.
4. The scenario explicitly sets the player volume control and audio element to zero/muted and uses playback rate 0.25 so short fixtures do not earn a Full Listen during automation. It asserts that no Full Listen callback occurs in timing samples. Record this condition alongside the measurements. `TIMEOUT_MS` can raise the functional timeout without changing the measured timestamps or the maintainer's latency threshold. The profile disables safe-browsing, telemetry, update, and DNS-over-HTTPS background features, but those preferences are not a substitute for the external server/network sandbox.
5. Direct harness GETs used to capture expected prepared responses and full candidate audio decodes are observation reads, not click-path requests. Prepared responses are recorded separately as `initialPrepared`, per-sample `preparedResponse`, and `finalPrepared`; candidate HTTP/decode duration/sample-rate/channel results are recorded in `candidateAudioChecks`, with duplicate decodes cached. Candidate decoding runs only in a fresh `DECODE_ONLY=1` process after timing and the immediate DB comparison, never in the timing process. The proxy request count starts immediately before the real click.
6. Valid and fallback distributions are never pooled. Intentional response holds are identified and response-to-fallback is reported separately from click-to-fallback. A ready empty list is valid in the general contract and retains context in `ready`; the large scenario separately requires exactly 25 raw candidates and actual Queue growth for **every** Track and Album selection, so a context-only large PASS is rejected.
7. **No numeric latency threshold is invented.** Before the final large run, the maintainer must record `MAX_VALID_CLICK_TO_AUDIO_MS` and `MAX_FALLBACK_CLICK_TO_AUDIO_MS`. `REQUIRE_LARGE=1` refuses to run without both, at least three samples, explicit Track/Album anchors, Album coverage, and the exact expected Library shape.
8. Run timing-sensitive acceptance sequentially, without Docker builds, other browser suites, or production-scale Rust tests contending for CPU/disk/network.

## Disposable small smoke procedure

Run from the repository root. This procedure uses a random loopback port and a unique workspace; it does not invoke Docker or port 8888.

```bash
cargo build --locked
RUN_ID="$(python3 -c 'import uuid; print(uuid.uuid4().hex)')"
WORKSPACE="/tmp/opencode/issue24-smoke-$RUN_ID"
PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')"

python3 scripts/issue24_acceptance.py fixture \
  --workspace "$WORKSPACE" --tracks 4 --media-files 6 --relations 2 --workers 2

APP_PID=""
cleanup() {
  if [[ -n "$APP_PID" ]]; then
    kill -TERM "$APP_PID" >/dev/null 2>&1 || true
    wait "$APP_PID" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

DATA_DIR="$WORKSPACE/data" MUSIC_DIR="$WORKSPACE/music" PORT="$PORT" RUST_LOG=error \
  target/debug/my-buddy-matt >"$WORKSPACE/app.log" 2>&1 &
APP_PID=$!

python3 scripts/issue24_acceptance.py wait-ready \
  --base-url "http://127.0.0.1:$PORT" --output-dir "$WORKSPACE/evidence/ready" \
  --timeout 60 --expected-tracks 4 --expected-media-files 6
python3 scripts/issue24_acceptance.py consistent-copy \
  --database "$WORKSPACE/data/app.db" --output "$WORKSPACE/evidence/before-click.db" \
  --evidence "$WORKSPACE/evidence/before-click-copy.json"
python3 scripts/issue24_acceptance.py snapshot \
  --database "$WORKSPACE/evidence/before-click.db" --output "$WORKSPACE/evidence/before-click.json"

APP_URL="http://127.0.0.1:$PORT" \
OUTPUT_DIR="$WORKSPACE/evidence/browser" \
SAMPLES=1 INCLUDE_ALBUM=1 EXPECTED_TRACKS=4 EXPECTED_MEDIA_FILES=6 \
  node scripts/issue-24-browser-scenario.mjs

python3 scripts/issue24_acceptance.py consistent-copy \
  --database "$WORKSPACE/data/app.db" --output "$WORKSPACE/evidence/after-click.db" \
  --evidence "$WORKSPACE/evidence/after-click-copy.json"
python3 scripts/issue24_acceptance.py snapshot \
  --database "$WORKSPACE/evidence/after-click.db" --output "$WORKSPACE/evidence/after-click.json"
python3 scripts/issue24_acceptance.py compare \
  --before "$WORKSPACE/evidence/before-click.json" --after "$WORKSPACE/evidence/after-click.json" \
  --output "$WORKSPACE/evidence/click-db-comparison.json" --require-schema-unchanged

APP_URL="http://127.0.0.1:$PORT" \
OUTPUT_DIR="$WORKSPACE/evidence/candidate-decode" \
DECODE_ONLY=1 SAMPLES=1 INCLUDE_ALBUM=1 EXPECTED_TRACKS=4 EXPECTED_MEDIA_FILES=6 \
  node scripts/issue-24-browser-scenario.mjs

python3 scripts/issue24_acceptance.py verify-music \
  --workspace "$WORKSPACE" --output "$WORKSPACE/evidence/music-after-browser.json"

python3 scripts/issue24_acceptance.py capture \
  --base-url "http://127.0.0.1:$PORT" --output-dir "$WORKSPACE/evidence/review-pages" \
  --path / --path /library --path /artists --path /albums \
  --path /mixes --path /recent --path /metadata --path /credits

kill -TERM "$APP_PID"
wait "$APP_PID" || true
APP_PID=""

python3 scripts/issue24_acceptance.py consistent-copy \
  --database "$WORKSPACE/data/app.db" --output "$WORKSPACE/evidence/after-decode.db" \
  --evidence "$WORKSPACE/evidence/after-decode-copy.json"
python3 scripts/issue24_acceptance.py snapshot \
  --database "$WORKSPACE/evidence/after-decode.db" --output "$WORKSPACE/evidence/after-decode.json"
python3 scripts/issue24_acceptance.py compare \
  --before "$WORKSPACE/evidence/after-click.json" --after "$WORKSPACE/evidence/after-decode.json" \
  --output "$WORKSPACE/evidence/decode-db-comparison.json" --require-schema-unchanged
```

If a step fails, the EXIT trap stops only `$APP_PID`; retain the unique workspace and logs, and mark the evidence FAILED. Do not delete or reuse the workspace to make a failure disappear. The browser's `PASS_FUNCTIONAL_SCENARIO` and `PASS_CANDIDATE_DECODE` are deliberately not final #24 acceptance.

To create only blank evidence templates:

```bash
python3 scripts/issue24_acceptance.py init \
  --output-dir "/tmp/opencode/issue24-evidence-$(python3 -c 'import uuid; print(uuid.uuid4().hex)')"
```

## Future large-Library execution (gated; do not run from this planning branch)

After the main integrator confirms A+G+B and supplies the missing contracts:

1. Record the exact integrated candidate commit and clean review base. Complete the preflight and maintainer threshold fields in the evidence template.
2. Create a unique large workspace with:

   ```bash
   python3 scripts/issue24_acceptance.py fixture \
     --workspace "$WORKSPACE" --tracks 58566 --media-files 118478 \
     --relations 100 --workers 8
   ```

   Ensure sufficient temporary disk for Media Files, SQLite prepared rows, consistent copies, and logs. Fixture generation and hashing are not click-latency measurements.
3. Build the exact reviewed binary/image with locked dependencies. Record Git commit, binary SHA-256, image ID/digest, and the binary extracted from `/usr/local/bin/my-buddy-matt` in the image. Start only a disposable Instance/container with a unique name/port/volume and `Music:ro`.
4. Run readiness with mandatory scanning-time HTTP evidence, save first/middle/last prepared responses, and capture the immediate pre-click DB state:

   ```bash
   python3 scripts/issue24_acceptance.py wait-ready \
     --base-url "http://127.0.0.1:$PORT" --output-dir "$WORKSPACE/evidence/ready" \
     --expected-tracks 58566 --expected-media-files 118478 --require-scanning-health
   python3 scripts/issue24_acceptance.py consistent-copy \
     --database "$WORKSPACE/data/app.db" --output "$WORKSPACE/evidence/before-click.db" \
     --evidence "$WORKSPACE/evidence/before-click-copy.json"
   python3 scripts/issue24_acceptance.py snapshot \
     --database "$WORKSPACE/evidence/before-click.db" --output "$WORKSPACE/evidence/before-click.json"
   ```

5. Select explicit first/middle/last Track and Album paths using read-only queries on a disposable consistent copy. For each anchor set, run:

   ```bash
   APP_URL="http://127.0.0.1:$PORT" \
   OUTPUT_DIR="$WORKSPACE/evidence/browser-$ANCHOR_LABEL" \
   TRACK_PATH="/tracks/$TRACK_ID" ALBUM_PATH="/albums/$ALBUM_ID" \
   SAMPLES=3 INCLUDE_ALBUM=1 REQUIRE_LARGE=1 \
   EXPECTED_TRACKS=58566 EXPECTED_MEDIA_FILES=118478 \
   MAX_VALID_CLICK_TO_AUDIO_MS="$MAINTAINER_VALID_THRESHOLD" \
   MAX_FALLBACK_CLICK_TO_AUDIO_MS="$MAINTAINER_FALLBACK_THRESHOLD" \
     node scripts/issue-24-browser-scenario.mjs
   ```

   **Immediately after each browser run, before any rescan/restart**, capture and compare all logical tables and the schema. No changes are expected in these short no-Full-Listen samples; any changed table is unexpected and fails this policy:

   ```bash
   python3 scripts/issue24_acceptance.py consistent-copy \
     --database "$WORKSPACE/data/app.db" --output "$WORKSPACE/evidence/after-click-$ANCHOR_LABEL.db" \
     --evidence "$WORKSPACE/evidence/after-click-$ANCHOR_LABEL-copy.json"
   python3 scripts/issue24_acceptance.py snapshot \
     --database "$WORKSPACE/evidence/after-click-$ANCHOR_LABEL.db" \
     --output "$WORKSPACE/evidence/after-click-$ANCHOR_LABEL.json"
   python3 scripts/issue24_acceptance.py compare \
     --before "$WORKSPACE/evidence/before-click.json" \
     --after "$WORKSPACE/evidence/after-click-$ANCHOR_LABEL.json" \
     --output "$WORKSPACE/evidence/click-db-$ANCHOR_LABEL-comparison.json" \
     --require-schema-unchanged
   ```

   Only after that comparison, run candidate playability in a **fresh** browser process/profile so decoding cannot warm the timing path:

   ```bash
   APP_URL="http://127.0.0.1:$PORT" \
   OUTPUT_DIR="$WORKSPACE/evidence/candidate-decode-$ANCHOR_LABEL" \
   DECODE_ONLY=1 INCLUDE_ALBUM=1 REQUIRE_LARGE=1 \
   EXPECTED_TRACKS=58566 EXPECTED_MEDIA_FILES=118478 \
   TRACK_PATH="/tracks/$TRACK_ID" ALBUM_PATH="/albums/$ALBUM_ID" \
     node scripts/issue-24-browser-scenario.mjs
   ```

   Decode-only mode skips every click loop, fully decodes each unique candidate, and rechecks status/provenance afterward. Timing mode performs no candidate decoding and records `candidateAudioDecode: PENDING_SEPARATE_DECODE_ONLY_RUN` until this separate evidence exists.

6. Run `verify-music` and the unchanged rescan with exact pre/post prepared-response evidence:

   ```bash
   PREPARED_PATH="/api/tracks/$TRACK_ID/up-next"
   python3 scripts/issue24_acceptance.py capture \
     --base-url "http://127.0.0.1:$PORT" --output-dir "$WORKSPACE/evidence/before-rescan" \
     --path /api/up-next/status --path "$PREPARED_PATH"
   python3 scripts/issue24_acceptance.py rescan \
     --base-url "http://127.0.0.1:$PORT" --output-dir "$WORKSPACE/evidence/rescan" \
     --expected-tracks 58566 --expected-media-files 118478 --require-scanning-health
   python3 scripts/issue24_acceptance.py capture \
     --base-url "http://127.0.0.1:$PORT" --output-dir "$WORKSPACE/evidence/after-rescan" \
     --path /api/up-next/status --path "$PREPARED_PATH"
   python3 scripts/issue24_acceptance.py compare-captures \
     --before "$WORKSPACE/evidence/before-rescan" --after "$WORKSPACE/evidence/after-rescan" \
     --output "$WORKSPACE/evidence/rescan-http-comparison.json" \
     --require-unchanged "$PREPARED_PATH" --allow-changed /api/up-next/status
   ```

   The prepared body comparison includes `prepared_at` and provenance. Status changes such as reuse counters are allowed explicitly, not ignored. `rescan/ready/wait-ready.json` retains every poll attempt, including errors and non-200 responses, and every observed scanning interval is validated; `--require-scanning-health` additionally requires an observation, while current health is always required at completion. `compare-captures` rejects failed source captures and every non-200 response, even when identical or allowlisted. Then run completed-restart and the gated scoring/order/anchor restart procedures. After every stopped/checkpointed state, use `consistent-copy` and `snapshot`; use an explicit `compare` allowlist for every permitted difference. No policy produces `COMPARED`, not acceptance.
7. Add and run the G refill adapter only after its merged contract arrives. Add and run B's container recreation/backup/rollback commands only after B's persistence gate is available.
8. Run all suites and independent **pre-deployment** reviews. Only then request separate deployment authorization. After authorized deployment, collect the post-deployment evidence and complete independent post-deployment Spec verification before closing #24.

### Gated restart runbook

The application already exposes deterministic test gates; use them only in disposable workspaces:

- `MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR` selects a gate directory outside read-only Music.
- `scoring-waiting-N` / `scoring-release-N`, `order-waiting-N` / `order-release-N`, and unprefixed `waiting-N` / `release-N` synchronize scoring, global-order, and anchor batches.
- Capture `/api/up-next/status` at each waiting gate. Stop the process without deleting the data directory. Restart with a new gate directory and the same candidate limit/batch size. Prove the relevant cursor advances from its durable value and prior prepared responses remain byte-identical. Release every remaining gate and wait for completion.
- Use a fresh large workspace for each phase so one interruption does not mask another. Existing small tests `prepared_up_next_restart_resumes_persistent_scoring_progress`, `prepared_up_next_restart_resumes_persistent_base_order_progress`, and `prepared_up_next_restart_resumes_batches_and_reuses_completed_lists` define the expected cursor semantics.

Record gate filenames, statuses, process IDs, timestamps, and raw logs. Do not use short timeouts as proof of resume; use the deterministic gates.

### Field-level persistence comparison policy

Whole-row hashes are appropriate for CLICK-Z, where no change is expected. B may require a narrower projection when a reviewed policy allows run IDs, worker tokens, or timestamps to change. For example, a projection over **currently documented** run fields can exclude only fields B explicitly declares mutable:

```bash
python3 scripts/issue24_acceptance.py snapshot \
  --database "$CONSISTENT_COPY" --output "$PROJECTED_SNAPSHOT" \
  --columns up_next_runs=scanner_generation,ranker_version,ranking_date,input_fingerprint,input_revision,weights_fingerprint,candidate_limit,batch_size,status,total_tracks,scored_tracks,completed_tracks,reused_tracks
```

Projected rows are ordered and hashed only by the listed protected columns. Use identical projections before/after and `compare --require-unchanged up_next_runs`; add separate projections for prepared lists/candidates and all other protected content. The main integrator must confirm or replace this example with B's merged field policy. `--allow-changed TABLE` and `--allow-schema-change` are valid only when the reviewed policy names that exact allowance. Any unlisted table change fails an explicit comparison; omitting a policy yields `COMPARED`, never PASS. Schema hashes still cover the full schema unless the explicit schema allowance applies.

## Complete verification suite for the integrated candidate

Save each raw log and exit code in the evidence workspace. Do not run these in parallel with latency measurements.

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked --all-targets
cargo test --locked --doc
python3 -m unittest discover -s tests -p 'test_*.py' -v
node --test tests/test_issue24_browser_scenario.mjs

# Explicit, isolated production-scale test; ignored during routine cargo test.
cargo test --release --locked --test app_shell \
  prepared_up_next_processes_production_scale_library_in_bounded_batches \
  -- --ignored --exact --nocapture

cargo build --locked
node scripts/player-up-next-browser-test.mjs
node scripts/player-status-browser-test.mjs
node scripts/player-full-listen-browser-test.mjs
python3 scripts/recent-browser-test.py
python3 scripts/artist-browser-test.py
python3 scripts/browser-smoke-test.py
node scripts/issue-24-browser-scenario.mjs  # timing only, with disposable APP_URL/OUTPUT_DIR
DECODE_ONLY=1 node scripts/issue-24-browser-scenario.mjs  # separate fresh decode-only evidence, same required target environment
```

For the already reviewed unique image, run the existing empty-Library container regression with its temporary directory redirected into a unique `/tmp/opencode` location:

```bash
mkdir -p "/tmp/opencode/issue24-docker-tmp-$RUN_ID"
TMPDIR="/tmp/opencode/issue24-docker-tmp-$RUN_ID" \
SKIP_BUILD=1 IMAGE="$UNIQUE_CANDIDATE_IMAGE" \
  ./scripts/container-smoke-test.sh
```

That smoke proves only its documented empty-Library/read-only/Host-restart behavior; it does not satisfy large prepared-list persistence or B's named-volume upgrade gate. If E's build-cache regression is required, run `scripts/verify-container-build-cache.sh` separately with a unique `TMPDIR`/`IMAGE` and without opt-in contended timing enforcement. Do not treat its build timings as player measurements.

## Exact integration inputs needed from G/#22

The main integrator must supply the merged commit and updated contract/documentation for:

1. Refill HTTP route/method, request and response schemas, anchor/cursor/exclusion inputs, Session/idempotency identity, and provenance fields.
2. Player DOM selectors and `data-*` states for pending/appended/failed refill, exhaustion semantics, visible error text, and Replay/new-Session behavior.
3. The deterministic way to force a short initial list and a known refill batch (test environment, fixture, or API), including expected candidate IDs/order.
4. Cancellation observation for new manual selection and full reload; restart token/provenance and valid-work reuse fields.
5. Failure-injection point and the required no-retry-loop observation window.
6. G-owned migration/table names and the protected-content comparison policy shared with B.
7. G's focused test names and any required changes to the new I-owned browser scenario. No existing player script should be edited implicitly; provide exact instructions if one must change.
8. A barrier/mechanism for **concurrent** duplicate events and retries, the expected response for each caller, and the server-side execution counter/proof that exactly one shared refill executed.
9. Whether cancellation aborts server work or only fences/ignores a late response, plus the observable post-cancellation DB, cursor, and provenance assertion for both new selection and full reload.

Until then, `REFILL-01` and the browser evidence's `pending.gRefill` remain PENDING.

## Exact integration inputs needed from B/#23

The main integrator must supply the merged commit and executable contract for:

1. Backup, restore, rollback, upgrade-rehearsal, and container-recreation script names/CLIs, required environment, and raw evidence outputs.
2. Disposable and authorized-deployment volume naming, same-volume identity proof, read-only Music mount verification, and explicit old/new container/image IDs.
3. Backup consistency mechanism, versioning, immutable SHA-256/logical manifests, restore validation, rollback steps, and old-binary compatibility floor.
4. Migration version/idempotency evidence and the protected-table/content policy for Library rows, Track Identity, Full Listens, Playback Sessions, Mixes/Mix Plays, Enrichment, cached Metadata, prepared lists, and provenance.
5. The prepared-work reuse assertion and allowed differences for scanner/run metadata, worker tokens, timestamps, and schema migrations.
6. B's passing persistence-gate evidence on a copy of the large DB and its automated preservation tests.
7. The separate maintainer authorization record required before any live 8888 deployment. This planning harness must not be pointed at that Instance.
8. The mechanism that enforces and verifies backup-file immutability/version protection (not merely a mutable hash file), including tamper/replacement testing and retention rules.
9. The rollback branch policy: when old-binary same-DB rollback is valid versus when backup restoration is required, and the evidence required for each branch.

## Evidence and review completion

Use the generated `evidence.json` / `evidence.md`, raw browser JSON, HTTP captures, Music verification, DB snapshots/comparisons, and the two review templates. After updating JSON with actual results, regenerate Markdown without changing the JSON: `python3 scripts/issue24_acceptance.py render --evidence "$EVIDENCE_JSON" --output "$NEW_REPORT_MD"`. A status may change from PENDING only with actual raw evidence at the same candidate commit. Preserve failed runs and their logs. The main integrator owns any later extension of existing shared scripts/tests; this branch intentionally changes no application source, existing player script, shared Rust test, migration, or deployment file.
