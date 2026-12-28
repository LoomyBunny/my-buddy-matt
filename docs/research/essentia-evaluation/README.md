# Offline Essentia recommendation-quality evaluation harness

`scripts/essentia_evaluation.py` is a standard-library-only offline harness for comparing the existing `local-mix-v1` ranker with `MIX_SONIC_WEIGHT=0` against the recorded current sonic configuration. It does not implement a Python version of production scoring and does not change production code.

**Current real evaluation status: PENDING.** See the [2026-12-27 research report](../2026-12-27-essentia-recommendation-quality-evaluation.md). The JSON files in this directory are non-runnable templates containing `null`, empty criteria, and PENDING states; they are not evidence.

## Safety contract and resource bounds

- The source DB and new output directory must be under `/tmp/opencode`; the output must not already exist. Use a consistent, checkpointed disposable DB copy from the reviewed backup process, never the live DB. Source symlinks and `-wal`/`-shm` sidecars are forbidden: create/checkpoint the disposable backup first rather than deleting sidecars ad hoc.
- The harness freezes one SQLite backup through an `immutable=1` source connection before extracting labels or preparing arms, preventing source-open WAL/SHM creation. Canonical source paths are reused for every check. Labels and both ranking copies therefore come from the same snapshot. Snapshot/base journal mode is forced to checkpointed `DELETE`; source, sidecar absence, and snapshot hashes are verified again after ranking. Only prepared copies are writable.
- Music must actually be supplied read-only by the maintainer. The harness never intentionally writes Music and does not probe it with a test write. Each existing app scanner must publish `waiting-0`, which occurs before directory traversal, and the gate is never released. The CLI requires maintainer-supplied read-only mount/permission evidence, but recording that evidence is **not independent verification**.
- `ranking.binary_sha256` pins the exact artifact. The CLI preflights that hash against empty disposable Music and requires the pre-Music gate before exposing the real path. The binary is rehashed immediately before every spawn, before every ranking request, and during cleanup after the final request. This is not proof against a malicious binary.
- The real adapter starts an existing executable directly, not a container, against two disposable data directories. It makes only direct loopback HTTP requests to those children and never builds or downloads the binary. Child proxy variables and `MUSICBRAINZ_BASE_URL` point to a closed loopback port as defense in depth. The existing server binds `0.0.0.0`; actual network-namespace/firewall isolation is a maintainer gate. The CLI records the supplied evidence but does not independently prove it.
- There is no Essentia, NumPy, TensorFlow, downloader, scheduler, container, MusicBrainz, AcoustID, ListenBrainz, or model-setup integration. No audio inference occurs. Real setup/inference remains a separate explicit maintainer action.
- Sample/candidate/case safety bounds are 500/250/50. Every anchor and candidate must be in the manually reviewed sample. All other playable Tracks are added to request exclusions. **Only the scored/returned pool is bounded**: production loads all playable Library rows and stats before applying exclusions for every case and arm, so DB I/O, memory, and runtime are not whole-Library-bounded. Requests time out after 120 seconds. This is not a whole-Library enrichment run or a whole-Library quality estimate.

## Decision must be pre-registered

Start with [`maintainer-decision.template.json`](maintainer-decision.template.json). It has top-level and acceptance-threshold status `PENDING`, no criteria, and go/no-go `PENDING`/`null`; the harness rejects it.

Before seeing any ranking result, the maintainer must:

1. Copy it to the disposable input directory.
2. Set top-level and `acceptance_threshold.status` to `PRE_REGISTERED`.
3. Keep `primary_signal` as `explicit_feedback` and add at least one criterion with a supported numeric `metric` path, an operator from `>=`, `<=`, `>`, `<`, `==`, `!=`, a finite numeric `value`, and `rationale`, plus an overall rationale. Supported paths cover the reported arm/delta explicit-feedback and Full Listen metrics, Artist diversity, manual preference rate, missing-data counts, and coverage. `same_anchor_cross_selection_mix_plays_supporting_only` is reported as supporting evidence but is deliberately excluded from acceptance-criterion paths. See `SUPPORTED_CRITERION_METRICS` in the harness. Unknown paths, malformed operators, nulls, and nonnumeric values are rejected. The harness does not suggest threshold values.
4. Fill `pre_registration.registered_by` and `registered_at`; keep `results_seen: false`.
5. Keep `go_no_go.status` as `PENDING` and `go_no_go.decision` as `null`.

The execution boundary revalidates this file, hashes its exact bytes, and preserves a copy as `pre-registered-decision.json` before starting a ranker. The report evaluates each supported criterion as PASS, FAIL, or NOT_MEANINGFUL and records actual values, but **always leaves go/no-go PENDING**. After reviewing results, the maintainer must record GO or NO-GO separately with reviewer/date/rationale and the preserved hash. Changing the threshold after results invalidates the run.

## Sample manifest

Start with [`sample-manifest.template.json`](sample-manifest.template.json) and replace every null/empty placeholder through real review. Important fields:

- `sample.genre_strata`: at least two disjoint, manually reviewed genres. Each needs Track IDs, reviewer, timestamp, and rationale. The top level needs a representativeness rationale, `manual_review_complete: true`, and `volkerball_only: false`. These are maintainer attestations; software cannot prove representativeness.
- `ranking`: Host `user_id` (the HTTP endpoint is Host-only), full source commit, expected `local-mix-v1` and `explicit-feedback-v1` contracts, exact binary SHA-256, and actual effective genre/history/current-sonic/diversity weights. Expected versions are bound to the reviewed source/binary; historical label versions are recorded separately. Do not assume checkpoint defaults if deployment overrides exist.
- `cases[].candidate_track_ids`: the complete desired reviewed post-context/post-training-feedback pool, at most 250. The harness validates playability, context, and remaining negative feedback, then excludes every other playable Track. Both responses must exactly match this set.
- `feedback_ids`: held-out explicit feedback rows. Track signals must target reviewed candidates; every row must have `anchor_track_id` equal to the case anchor and the expected feedback ranker version. Likes are positive relevance. Dislike/Not interested are negative Tracks. Exclude Artist expands to reviewed candidates using credited Artists with Album Artist fallback. Positive and negative labels for the same Track are rejected. Album/Mix feedback is rejected because the current row cannot prove its selection context; use a Track-selection case or design a new reviewed context contract.
- `full_listen_ids`: held-out supporting Full Listen **label IDs**. General Full Listen labels must match both the case selection and starting anchor. **History holdout is separate and Track-disjoint**: after deriving all explicit, Full Listen, Mix Play, and manual-comparison labeled Tracks, the harness automatically queries and removes every Host Full Listen for those Tracks. Additional cross-context rows become `history_only_full_listen_ids`; they are removed as ranking inputs but never become labels or undergo label-context checks. Label IDs and history-only IDs are reported separately, and residual history after expansion aborts the run.
- `mix_plays`: references to a subset of those Full Listen label IDs plus Mix ID and Session ID. The harness requires a Mix-selected Session, immutable Mix membership, and the same starting anchor. A global Track play is not a Mix Play. A Mix Play from another selection is explicitly marked `same_anchor_cross_selection_supporting_only`; its metrics are named `same_anchor_cross_selection_mix_plays_supporting_only` and excluded from acceptance-criterion paths. Mix Play occurrences are excluded from general Full Listen metrics to avoid double counting.
- `manual_comparisons`: reviewed Track pairs with preferred/alternative IDs, reviewer, date, and rationale. Both Tracks must be candidates. These produce preferred-higher/lower and paired current-versus-off outcomes, not fabricated arm-level A/B votes.

Feedback and Full Listen row IDs must be disjoint across cases. All held-out rows are removed globally from both copies. Recall/NDCG denominators use **unique Track IDs**, while explicit-feedback/Full Listen/Mix Play/manual label row counts are reported separately.

## Exact real-run command

This is an **explicit maintainer action**, not a command run during development of the harness. Use a new unique output path and an already reviewed binary. Building the binary, creating/checkpointing the source copy, establishing read-only Music and network isolation, real Essentia setup, and real inference are separate actions; none is automated here. Replace the two evidence placeholders with the actual verification commands and output; the harness records but does not independently validate them.

```bash
python3 scripts/essentia_evaluation.py \
  --manifest /tmp/opencode/ESSENTIA_RUN_INPUT/sample.json \
  --decision /tmp/opencode/ESSENTIA_RUN_INPUT/decision.pre-registered.json \
  --source-db /tmp/opencode/ESSENTIA_RUN_INPUT/app-disposable-source.db \
  --music-dir /path/to/read-only/music \
  --binary /path/to/existing/my-buddy-matt \
  --music-read-only-evidence 'MAINTAINER COMMAND AND ro MOUNT/PERMISSION OUTPUT' \
  --network-isolation-evidence 'MAINTAINER NAMESPACE/FIREWALL COMMAND AND OUTPUT' \
  --output-dir /tmp/opencode/essentia-evaluation-UNIQUE
```

The two arms use identical weights except sonic `0` versus `ranking.weights.sonic_current`. Requests use `limit: null` to obtain complete orderings. A ranker-version, anchor, count, candidate-set, duplicate-ID, binary-hash, or UTC-date mismatch aborts the run. Existing-binary initialization may write migration/scan/Up Next state in the copies, so byte identity is asserted before startup and exact logical candidate-pool equality afterward; the report states this distinction.

## Metrics and evidence hierarchy

- **Primary:** held-out explicit Likes produce binary unique-Track Recall@25 and NDCG@25. Recall is retrieved relevant Tracks divided by all relevant candidate Tracks. NDCG uses `1/log2(rank + 1)` gain and the ideal binary ordering. Macro averages include only cases where the metric is meaningful; micro Recall pools hits and relevant counts. Empty denominators produce `null` plus a reason, not zero.
- **Negative explicit feedback:** `negative_label_avoidance_fraction = 1 − (unique negative labels in top 25 / all negative candidate labels)`. This can look high when many negative labels exist, so the report also gives `negative_top25_violation_rate = violations / returned top-25 Tracks` and its complementary slot-level avoidance rate, with macro/micro variants. Cases without negative labels produce `null`, and micro top-25 rates use only cases with negative evidence. None is folded into positive relevance; the maintainer must pre-register the chosen definition.
- **Supporting only:** context-matched held-out Full Listens and validated same-anchor Mix Plays have separate unique-Track Recall/NDCG results. They do not prove liking. Cross-selection Mix Plays are supporting-only, and Mix Play occurrences are not repeated in general Full Listen metrics. Mix Play Tracks belong to the selected Mix, which `local-mix-v1` excludes from that Mix's recommendation context, so same-context Mix Play Recall/NDCG is not meaningful.
- **Artist diversity:** unique credited Artist IDs, unique Artists per returned Track, adjacent shared-Artist pairs, and Album diversity for the top 25. Album Artist is the fallback only when no credited Track Artists exist.
- **Manual preferences:** per-arm preferred-higher/lower counts and paired current-win/current-loss/same outcomes. These are Track-level judgments, not blinded arm-level A/B tests.
- **Coverage:** logical/playable Tracks, current Preferred-Media-File Enrichment, stale Enrichment, and covered/missing BPM/key/energy/LUFS for Library, reviewed sample, and candidate union. Experimental 87-class maps are counted separately as valid/incomplete independent multi-label sigmoid outputs.
- **Missing data:** per-case anchor/candidate missingness and stale counts, candidate retention, and ordering equality for cases where anchor and every candidate lack all four low-level descriptors. That equality is consistent with neutral behavior but does not prove partially missing transitions; the existing Rust `missing_sonic_values_are_neutral` test checks the actual neutral `0.5` value.

`MIX_SONIC_WEIGHT=0` does **not** disable diversity or experimental genre-score affinity in base scoring. The comparison isolates low-level transition impact conditional on those remaining inputs; it does not validate the 87-class classifier.

## Outputs

- `prepared/source-snapshot.db`: frozen input used for both labels and ranking copies.
- `prepared-snapshot.json`: source/snapshot/copy hashes, holdout IDs, labels and row counts, effective requests, coverage, and actual SQL/JSON model provenance.
- `pre-registered-manifest.json` and `pre-registered-decision.json`: exact manifest and decision bytes revalidated and preserved before any ranker starts.
- `rankings.json`: exact requests, complete responses, and Track order for both arms.
- `report.json`: machine-readable provenance, safety evidence, labels, criterion evaluations, per-case and aggregate metrics, coverage, manual results, limitations, and PENDING decision.
- `report.md`: human-readable summary with primary/supporting evidence separated and go/no-go PENDING.
- `sonic-off/` and `sonic-current/`: disposable DB copies, paused scan gates, and child logs.

SQL analyzer/model versions and JSON runtime/model hashes are collected from current evaluated-pool Enrichment, with conflicts flagged. Missing/invalid hashes remain `null` with issues; pinned values from documentation are never substituted.

## Deterministic and opt-in adapter tests

```bash
python3 -m py_compile \
  scripts/essentia_evaluation.py \
  tests/test_essentia_evaluation.py \
  tests/test_essentia_evaluation_app.py
python3 -m unittest tests/test_essentia_evaluation.py -v
python3 -m unittest discover -s tests -p 'test_*.py' -v

# Optional, explicit fake-data test against an already built binary:
MY_BUDDY_MATT_TEST_APP_BINARY=/path/to/existing/my-buddy-matt \
  python3 -m unittest tests/test_essentia_evaluation_app.py -v
```

The 29 fake-ranker tests use deterministic three-genre DB/Music fixtures under `/tmp/opencode`. They cover paired pools, immutable frozen snapshots, WAL/symlink rejection, automatic history-only holdouts, label context, unique-Track versus occurrence counts, metric math and negative denominators, Mix Play attribution, manual results, missing data, SQL/JSON provenance (including nullable versions), manifest/binary mutation checks, typed criteria, cleanup, and decision pre-registration. Fake metrics and hashes are not real quality evidence.

The opt-in app test uses three fake Tracks and fake Enrichment to prove the actual binary changes order from `[2,3]` with sonic off to `[3,2]` with current sonic weight, while preserving source/Music bytes, holdout removal, scan gates, and shutdown. It is skipped unless `MY_BUDDY_MATT_TEST_APP_BINARY` is explicitly set. Existing Rust ranking tests remain the authority for production scoring behavior.
