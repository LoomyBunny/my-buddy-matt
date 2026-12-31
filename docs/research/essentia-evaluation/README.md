# Offline Essentia recommendation-quality evaluation harness

`scripts/essentia_evaluation.py` is a standard-library-only offline harness for comparing the existing `local-mix-v1` ranker without implementing a Python version of production scoring or changing production code. The harness keeps the existing `off` and `current` arms and adds `embedding`, `summary`, and `combined` arms for the similarity evaluation.

**Current real evaluation status: PENDING.** No real five-arm ranking result, acceptance threshold, listening assessment, or GO decision has been produced. See the [2026-12-30 implementation status](../2026-12-30-similarity-evaluation-harness.md) and the [2026-12-27 research report](../2026-12-27-essentia-recommendation-quality-evaluation.md), which documents the earlier two-arm protocol. The JSON files in this directory are non-runnable templates containing `null`, empty criteria, and PENDING states; they are not evidence.

## Arms and ranking weights

All arms use the same reviewed candidate pools and recorded genre, history, and diversity weights. The similarity/transition tier is:

| Arm | `MIX_SONIC_WEIGHT` | `MIX_EMBEDDING_WEIGHT` | `MIX_SUMMARY_WEIGHT` | Meaning |
|---|---:|---:|---:|---|
| `off` | `0` | `0` | `0` | Existing sonic-off control. |
| `current` | `ranking.weights.sonic_current` | `0` | `0` | **Baseline:** current transition only, with no embedding or summary signal. |
| `embedding` | `ranking.weights.sonic_current` | `ranking.weights.embedding` | `0` | Current transition plus the manifest embedding weight. |
| `summary` | `ranking.weights.sonic_current` | `0` | `ranking.weights.summary` | Current transition plus the manifest summary weight. |
| `combined` | `ranking.weights.sonic_combined` | `ranking.weights.embedding` | `ranking.weights.summary` | Manifest combined sonic, embedding, and summary tiers. |

The optional `ranking.weights` fields default to `embedding=0.60`, `summary=0.25`, `sonic_combined=0.15`, and `summary_weights={mfcc:0.25,chroma:0.25,spectral:0.25,rhythm:0.25}`. These are ranking inputs, not acceptance thresholds. Thus the default combined tier sums to 1.0. For every run, the effective `sonic_combined + embedding + summary` **must sum to 1.0**; this constraint does not replace the recorded `sonic_current` used by the baseline and single-signal arms. The four `summary_weights` configure MFCC, chroma, spectral, and rhythm sub-signals within summary similarity.

Every child environment variable used by the ranker is set explicitly for every arm, including zeroes. In particular, set `MIX_GENRE_WEIGHT`, `MIX_HISTORY_WEIGHT`, `MIX_SONIC_WEIGHT`, `MIX_EMBEDDING_WEIGHT`, `MIX_SUMMARY_WEIGHT`, `MIX_SUMMARY_MFCC_WEIGHT`, `MIX_SUMMARY_CHROMA_WEIGHT`, `MIX_SUMMARY_SPECTRAL_WEIGHT`, `MIX_SUMMARY_RHYTHM_WEIGHT`, `MIX_DIVERSITY_WEIGHT`, and `MIX_SIZE`; `summary_weights.mfcc`, `chroma`, `spectral`, and `rhythm` map respectively to the four `MIX_SUMMARY_*_WEIGHT` variables. Never inherit an omitted similarity setting from the parent environment. Disabled signals are passed as `0`, not left unset.

## Safety contract and resource bounds

- The source DB and new output directory must be under `/tmp/opencode`; the output must not already exist. Use a consistent, checkpointed disposable DB copy from the reviewed backup process, never the live DB. Source symlinks and `-wal`/`-shm` sidecars are forbidden: create/checkpoint the disposable backup first rather than deleting sidecars ad hoc.
- The harness freezes one SQLite backup through an `immutable=1` source connection before extracting labels or preparing arms, preventing source-open WAL/SHM creation. Canonical source paths are reused for every check. Labels and every arm's ranking copy therefore come from the same snapshot. Snapshot/base journal mode is forced to checkpointed `DELETE`; source, sidecar absence, and snapshot hashes are verified again after ranking. Only prepared copies are writable.
- If the source predates migrations 0020/0021, missing embedding/summary columns are read as `NULL` rather than causing a pre-start query failure. Existing-binary startup may migrate only the disposable copies. Similarity coverage describes the frozen pre-start source schema; it does not assume that startup backfilled any data.
- Music must actually be supplied read-only by the maintainer. The harness never intentionally writes Music and does not probe it with a test write. Each existing app scanner must publish `waiting-0`, which occurs before directory traversal, and the gate is never released. The CLI requires maintainer-supplied read-only mount/permission evidence, but recording that evidence is **not independent verification**.
- `ranking.binary_sha256` pins the exact artifact. The CLI preflights that hash against empty disposable Music and requires the pre-Music gate before exposing the real path. The binary is rehashed immediately before every spawn, before every ranking request, and during cleanup after the final request. This is not proof against a malicious binary.
- The real adapter starts an existing executable directly, not a container, against one disposable data directory per arm (five per run). It makes only direct loopback HTTP requests to those children and never builds or downloads the binary. Child proxy variables and `MUSICBRAINZ_BASE_URL` point to a closed loopback port as defense in depth. The existing server binds `0.0.0.0`; actual network-namespace/firewall isolation is a maintainer gate. The CLI records the supplied evidence but does not independently prove it.
- There is no Essentia, NumPy, TensorFlow, downloader, scheduler, container, MusicBrainz, AcoustID, ListenBrainz, or model-setup integration. No audio inference occurs. Real setup/inference remains a separate explicit maintainer action.
- Sample/candidate/case safety bounds are 500/250/50. Every anchor and candidate must be in the manually reviewed sample. All other playable Tracks are added to request exclusions. **Only the scored/returned pool is bounded**: production loads all playable Library rows and stats before applying exclusions for every case and arm, so DB I/O, memory, and runtime are not whole-Library-bounded. Requests time out after 120 seconds. All five app children start before ranking and remain alive concurrently, multiplying resident memory and DB I/O by up to five. This is not a whole-Library enrichment run or a whole-Library quality estimate.

The additional arms do not relax any of these controls.

## Decision must be pre-registered

Start with [`maintainer-decision.template.json`](maintainer-decision.template.json). It has top-level and acceptance-threshold status `PENDING`, no criteria, and go/no-go `PENDING`/`null`; the harness rejects it.

Before seeing any ranking result, the maintainer must:

1. Copy it to the disposable input directory.
2. Set top-level and `acceptance_threshold.status` to `PRE_REGISTERED`.
3. Keep `primary_signal` as `explicit_feedback` and add criteria with a supported numeric `metric` path, an operator from `>=`, `<=`, `>`, `<`, `==`, `!=`, a finite numeric `value`, and `rationale`, plus an overall rationale. For **each** experimental arm (`embedding`, `summary`, and `combined`), include at least one explicit-feedback quality criterion on either `arms.<arm>.explicit_feedback_primary.*` or `<arm>_minus_current.explicit_feedback_primary.*`, **and** a separate criterion whose metric is exactly `arms.<arm>.manual_preferences.preferred_higher_rate`. The required manual paths are therefore `arms.embedding.manual_preferences.preferred_higher_rate`, `arms.summary.manual_preferences.preferred_higher_rate`, and `arms.combined.manual_preferences.preferred_higher_rate`. Supported paths cover the reported arm/delta explicit-feedback and Full Listen metrics, Artist diversity, decisive and equal-score manual rates, missing-data counts, comparable-pair coverage under `arms.<arm>.missing_data.similarity_pair_coverage.<field>.coverage_percent`, and Library/sample/pool coverage. Maintainers should pre-register relevant pair-coverage thresholds when usable similarity inputs are required for GO. `same_anchor_cross_selection_mix_plays_supporting_only` is reported as supporting evidence but is deliberately excluded from acceptance-criterion paths. See `SUPPORTED_CRITERION_METRICS` in the harness. Unknown paths, malformed operators, nulls, and nonnumeric values are rejected. The harness does not suggest threshold values.
4. Fill `pre_registration.registered_by` and `registered_at`; keep `results_seen: false`.
5. Keep `go_no_go.status` as `PENDING` and `go_no_go.decision` as `null`.

The execution boundary revalidates this file, hashes its exact bytes, and preserves a copy as `pre-registered-decision.json` before starting a ranker. The report evaluates each supported criterion as PASS, FAIL, or NOT_MEANINGFUL and records actual values. Its generated top-level **`recommendation.decision`** is GO only if all criteria PASS, NO-GO if any criterion FAIL (including when another is NOT_MEANINGFUL), and PENDING if any criterion is NOT_MEANINGFUL and none FAIL. This derived recommendation is distinct from the maintainer `decision.go_no_go`, which **stays PENDING/`null`** in the template and report; do not pre-fill the generated recommendation in the maintainer template. Any later maintainer GO or NO-GO requires separate review with reviewer/date/rationale and the preserved hash; it is not inferred automatically. Changing the threshold after results invalidates the run.

## Sample manifest

Start with [`sample-manifest.template.json`](sample-manifest.template.json) and replace every null/empty placeholder through real review. The new similarity weight fields are optional and have the defaults above; the manifest template shows those defaults while required review fields remain null, and the separate decision template keeps criteria empty and PENDING. Important fields:

- `sample.genre_strata`: at least two disjoint, manually reviewed genres. Each needs Track IDs, reviewer, timestamp, and rationale. The top level needs a representativeness rationale, `manual_review_complete: true`, and `volkerball_only: false`. These are maintainer attestations; software cannot prove representativeness.
- `ranking`: Host `user_id` (the HTTP endpoint is Host-only), full source commit, expected `local-mix-v1` and `explicit-feedback-v1` contracts, exact binary SHA-256, and actual effective genre/history/current-sonic/diversity weights plus the similarity weights and summary subweights. Expected versions are bound to the reviewed source/binary; historical label versions are recorded separately. Do not assume checkpoint defaults if deployment overrides exist.
- `cases[].candidate_track_ids`: the complete desired reviewed post-context/post-training-feedback pool, at most 250. The harness validates playability, context, and remaining negative feedback, then excludes every other playable Track. Every arm response must exactly match this set.
- `feedback_ids`: held-out explicit feedback rows. Track signals must target reviewed candidates; every row must have `anchor_track_id` equal to the case anchor and the expected feedback ranker version. Likes are positive relevance. Dislike/Not interested are negative Tracks. Exclude Artist expands to reviewed candidates using credited Artists with Album Artist fallback. Positive and negative labels for the same Track are rejected. Album/Mix feedback is rejected because the current row cannot prove its selection context; use a Track-selection case or design a new reviewed context contract.
- `full_listen_ids`: held-out supporting Full Listen **label IDs**. General Full Listen labels must match both the case selection and starting anchor. **History holdout is separate and Track-disjoint**: after deriving all explicit, Full Listen, Mix Play, and manual-comparison labeled Tracks, the harness automatically queries and removes every Host Full Listen for those Tracks. Additional cross-context rows become `history_only_full_listen_ids`; they are removed as ranking inputs but never become labels or undergo label-context checks. Label IDs and history-only IDs are reported separately, and residual history after expansion aborts the run.
- `mix_plays`: references to a subset of those Full Listen label IDs plus Mix ID and Session ID. The harness requires a Mix-selected Session, immutable Mix membership, and the same starting anchor. A global Track play is not a Mix Play. A Mix Play from another selection is explicitly marked `same_anchor_cross_selection_supporting_only`; its metrics are named `same_anchor_cross_selection_mix_plays_supporting_only` and excluded from acceptance-criterion paths. Mix Play occurrences are excluded from general Full Listen metrics to avoid double counting.
- `manual_comparisons`: reviewed Track pairs with preferred/alternative IDs, reviewer, date, and rationale. Both Tracks must be candidates. These produce per-arm decisive preferred-higher/lower counts and rates, separate equal-score ties, plus paired current-versus-off and experimental-versus-current outcomes, not fabricated arm-level A/B votes. Equal scores are never resolved by deterministic position; pairs involving a tie are `indecisive` unless both arms have the same outcome. Real Track-pair listening preferences remain PENDING until supplied by the maintainer.

Feedback and Full Listen row IDs must be disjoint across cases. All held-out rows are removed globally from every arm copy. Recall/NDCG denominators use **unique Track IDs**, while explicit-feedback/Full Listen/Mix Play/manual label row counts are reported separately.

## Exact real-run command

This is an **explicit maintainer action**, not a command run during development of the harness. For a five-arm run, use a new unique output path and an already reviewed binary. Building the binary, creating/checkpointing the source copy, establishing read-only Music and network isolation, real Essentia setup, and real inference are separate actions; none is automated here. Replace the two evidence placeholders with the actual verification commands and output; the harness records but does not independently validate them.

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

The five arms use the exact tier table above and otherwise identical weights. Requests use `limit: null` to obtain complete orderings. A ranker-version, anchor, count, candidate-set, duplicate-ID, missing/non-finite score, binary-hash, or UTC-date mismatch aborts the run. Existing-binary initialization may write migration/scan/Up Next state in the copies, so byte identity is asserted before startup and exact logical candidate-pool equality afterward; the report states this distinction.

## Metrics and evidence hierarchy

Reports include every arm (`off`, `current`, `embedding`, `summary`, and `combined`) and the existing `current_minus_off` comparison. They also include `embedding_minus_current`, `summary_minus_current`, and `combined_minus_current`: each is **experimental arm minus current**, with undefined values remaining `null`, never converted to zero.

- **Primary:** held-out explicit Likes produce binary unique-Track Recall@25 and NDCG@25 for every arm and the experimental-minus-current deltas. Recall is retrieved relevant Tracks divided by all relevant candidate Tracks. NDCG uses `1/log2(rank + 1)` gain and the ideal binary ordering. Macro averages include only cases where the metric is meaningful; micro Recall pools hits and relevant counts. Empty denominators produce `null` plus a reason, not zero.
- **Negative explicit feedback:** `negative_label_avoidance_fraction = 1 − (unique negative labels in top 25 / all negative candidate labels)`. This can look high when many negative labels exist, so the report also gives `negative_top25_violation_rate = violations / returned top-25 Tracks` and its complementary slot-level avoidance rate, with macro/micro variants. Cases without negative labels produce `null`, and micro top-25 rates use only cases with negative evidence. None is folded into positive relevance; the maintainer must pre-register the chosen definition.
- **Supporting only:** context-matched held-out Full Listens and validated same-anchor Mix Plays have separate unique-Track Recall/NDCG results. They do not prove liking. Cross-selection Mix Plays are supporting-only, and Mix Play occurrences are not repeated in general Full Listen metrics. Mix Play Tracks belong to the selected Mix, which `local-mix-v1` excludes from that Mix's recommendation context, so same-context Mix Play Recall/NDCG is not meaningful.
- **Artist diversity:** unique credited Artist IDs, unique Artists per returned Track, adjacent shared-Artist pairs, and Album diversity for the top 25, reported for every arm. Album Artist is the fallback only when no credited Track Artists exist.
- **Manual preferences:** per-arm preferred-higher/lower counts and rates use decisive comparisons only; `equal_score` count/rate and paired `indecisive` outcomes are reported separately. An all-tie arm has a null preferred-higher rate and therefore cannot satisfy its required manual criterion. These are manual Track-pair listening judgments, not blinded arm-level A/B tests; no such real judgments are supplied by this document.
- **Coverage:** logical/playable Tracks, current Preferred-Media-File Enrichment, stale Enrichment, and covered/missing BPM/key/energy/LUFS for Library, reviewed sample, and candidate union. Embedding and MusicExtractor summary coverage are reported separately for each scope as `coverage.<scope>.similarity_signals.mean_embedding.coverage_percent` and `coverage.<scope>.similarity_signals.music_extractor_summary.coverage_percent`. These per-track percentages do not prove pairwise comparability. Per-case `candidate_similarity_pair_counts` / `candidate_pair_count` and aggregate `similarity_pair_coverage` separately count anchor/candidate pairs with matching embedding model hashes, equal MFCC/HPCP dimensions, HPCP vectors that remain finite and nonzero after production-compatible float32 conversion, and present scalar features (including valid zeroes). `music_extractor_summary_fully_comparable` is a strict all-six-component count, not an arm-weighted score; individual component paths are available for pre-registered thresholds. Missing, invalid, mismatched, or incompatible inputs remain visible and receive neutral behavior rather than Track exclusion. Experimental 87-class maps are counted separately as valid/incomplete independent multi-label sigmoid outputs.
- **Missing data:** per-case anchor/candidate low-level and similarity-input missingness, stale counts, candidate retention, and comparable-pair counts. Ordering equality is computed only for the original `off`/`current` sonic controls when anchor and every candidate lack all four low-level descriptors; it is N/A for similarity arms because low-level missingness does not imply missing similarity inputs. The existing Rust tests check the actual neutral `0.5` values.

`MIX_SONIC_WEIGHT=0` does **not** disable diversity or experimental genre-score affinity in base scoring. The off comparison isolates low-level transition impact conditional on those remaining inputs; none of the arms validates the 87-class classifier. Embedding and summary coverage is not itself a quality result.

## Outputs

- `prepared/source-snapshot.db`: frozen input used for labels and every arm's ranking copy.
- `prepared-snapshot.json`: source/snapshot/copy hashes, holdout IDs, labels and row counts, effective requests, coverage, and actual SQL/JSON model provenance.
- `pre-registered-manifest.json` and `pre-registered-decision.json`: exact manifest and decision bytes revalidated and preserved before any ranker starts.
- `rankings.json`: exact requests, complete responses, and Track order for all five arms.
- `report.json`: machine-readable provenance, safety evidence, labels, criterion evaluations, all-arm and delta metrics, embedding/summary coverage, manual results, limitations, generated top-level `recommendation`, and maintainer `decision.go_no_go` PENDING.
- `report.md`: human-readable summary with all arms, primary/supporting evidence separated, the generated recommendation, and maintainer go/no-go PENDING.
- `sonic-off/`, `sonic-current/`, `sonic-embedding/`, `sonic-summary/`, and `sonic-combined/`: disposable DB copies, paused scan gates, and child logs.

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

The fake-ranker tests use deterministic three-genre DB/Music fixtures under `/tmp/opencode` and cover snapshot, holdout, label-context, metric, provenance, mutation, cleanup, and decision checks. The opt-in app test uses fake Tracks and fake Enrichment and is skipped unless `MY_BUDDY_MATT_TEST_APP_BINARY` is explicitly set. These are development checks only: fake metrics, hashes, and orderings are not real quality evidence or listening assessments. The five-arm extension has deterministic fake-ranker coverage and an opt-in real-binary adapter test; existing Rust ranking tests remain the authority for production scoring behavior.
