# Essentia recommendation-quality evaluation — PENDING

**Report status: PENDING. No real recommendation-quality evaluation has been run.**

- Report prepared: 2026-12-27.
- Evaluation date: **PENDING**.
- Reviewed source checkpoint: `9508e8cc64a71204cd0e93f5a230992765936f4f`.
- Evaluation harness: `scripts/essentia_evaluation.py`, version `1.0.0`.
- Ranker selected for the protocol: `local-mix-v1` through the existing stateless local recommendation endpoint. This is not `local-up-next-v2`.
- Expected feedback contract: `explicit-feedback-v1`, bound to the reviewed source and exact binary hash rather than inferred from historical rows.
- Checkpoint default weights visible in source: genre `0.45`, history `0.35`, sonic `0.15`, diversity `0.05`. The **actual effective current configuration is PENDING maintainer confirmation** and must be recorded in the manifest rather than assumed from defaults.
- Analyzer/runtime versions and evaluated model hashes: **PENDING**. Hashes from the earlier feasibility spike are not represented as hashes measured by this evaluation.
- Representative real sample and manual reviews: **PENDING**.
- Read-only Music and network-isolation evidence: **PENDING maintainer verification**. Binary preflight does not replace these controls.
- Maintainer acceptance threshold: **PENDING**.
- Go/no-go decision: **PENDING**.

No live database or container, real Music Library, outbound request, model download, real Essentia setup/inference, or whole-Library run was used to prepare this report. The harness tests use deterministic disposable fake data; their outputs are test evidence only, not Library quality results.

## Required protocol

The tested harness in [`scripts/essentia_evaluation.py`](../../scripts/essentia_evaluation.py) implements the following protocol; execution against real data remains a separate explicit maintainer action:

1. Construct a bounded, manually reviewed sample with at least two disjoint genre strata and a written representativeness rationale. Volkerball alone is explicitly rejected. Every anchor and candidate must belong to the reviewed sample. Operational safety bounds are 500 sampled Tracks, 250 candidates per case, and 50 cases; these are not quality-acceptance thresholds.
2. Freeze one checkpointed SQLite backup through an `immutable=1` connection before extracting labels or preparing arms. Source symlinks and `-wal`/`-shm` sidecars are forbidden; canonical paths are reused for every check. Labels and both byte-identical ranking copies come from that same frozen snapshot; source, sidecar absence, and snapshot hashes are checked again after ranking.
3. Export held-out explicit feedback and Full Listen label IDs before ranking and remove them from both copies. Label occurrences are disjoint across cases. **History holdout is separate and Track-disjoint**: after deriving every explicit, Full Listen, Mix Play, and manual-comparison labeled Track, the harness automatically removes every Host Full Listen for those Tracks. Additional cross-context rows are recorded as `history_only_full_listen_ids`, never as labels, and do not undergo label-context checks. Label/history-only IDs are reported separately and residual history aborts the run. Recall/NDCG use unique Tracks and label row counts are reported separately.
4. Bind labels to context. Explicit feedback requires the case anchor and expected feedback version; Album/Mix feedback is rejected as unverifiable with the current row. General Full Listens must match case selection and starting anchor. Mix Plays require their own Mix-selected Session, immutable Mix membership, and the same anchor. Cross-selection Mix Plays are marked supporting-only and excluded from general Full Listen metrics to avoid double counting.
5. Use explicit per-case candidate pools. The harness adds all other playable Track IDs to request exclusions, leaving production context and feedback filtering unchanged. It requires complete (`limit: null`) responses and verifies the exact same post-context/post-training-feedback candidate ID set in both arms before computing metrics. **Only the scored/returned pool is bounded**: production still loads all playable rows/stats per case and arm, so DB I/O, memory, and runtime are not whole-Library-bounded.
6. Pin the exact binary SHA-256 and preflight it against empty disposable Music before exposing the real path; rehash immediately before every spawn, every ranking request, and cleanup. Revalidate and preserve the exact manifest and decision before ranking. Run existing `local-mix-v1` code with identical genre/history/diversity weights and `MIX_SONIC_WEIGHT=0` versus the recorded current sonic weight. No production ranking code is changed or reimplemented in Python. Both scanners must reach the pre-traversal gate and remain paused. Only loopback requests to disposable children are used; actual read-only Music and network isolation remain maintainer gates.
7. Require one UTC ranking date across the paired run. Record source commit, manifest/binary/snapshot hashes, harness/ranker/feedback versions, all weights, sample construction, SQL/JSON model provenance, labels and row counts, requests, responses, safety evidence, criterion evaluations, and limitations.

## Results

Every real result below is **PENDING**, not zero and not a failing grade.

| Evidence | Sonic off | Current sonic | Status / interpretation |
|---|---:|---:|---|
| Primary explicit-like unique-Track Recall@25, macro and micro | PENDING | PENDING | Primary quality signal |
| Primary explicit-like unique-Track NDCG@25, macro | PENDING | PENDING | Binary like relevance; meaningful only for cases with held-out likes |
| Dislike / Not interested / Exclude Artist label-avoidance fraction, top-25 violation/avoidance rates | PENDING | PENDING | Primary negative-feedback evidence with explicit denominators; never folded into positive relevance |
| Held-out context-matched Full Listen Recall@25 / NDCG@25 | PENDING | PENDING | Supporting unique-Track retrieval evidence only; not proof of liking |
| `same_anchor_cross_selection_mix_plays_supporting_only` Recall@25 / NDCG@25 | PENDING | PENDING | Supporting only; explicit cross-selection estimand, excluded from acceptance-criterion paths and not double-counted as Full Listens |
| Artist diversity@25 and adjacent same-Artist pairs | PENDING | PENDING | Computed from credited Artist IDs, with Album Artist fallback |
| Manual Track-pair preference results | PENDING | PENDING | Reviewer judgments, not blinded arm-level A/B results |
| Library/sample/pool coverage | PENDING | PENDING | Playable, current Enrichment, stale Enrichment, and per-descriptor missingness |
| Missing-data behavior | PENDING | PENDING | Pool retention plus all-missing ordering consistency; partial-missing neutrality is not proven by that check |

### Low-level descriptors are separate from genre inference

BPM, musical key, energy, and loudness (LUFS) are reported as low-level descriptor coverage. The experimental 87-class MTG-Jamendo outputs are reported separately as independent multi-label sigmoid score maps, with valid/incomplete map counts and actual SQL/JSON model provenance. They are not ground-truth genres or calibrated probabilities.

**Important confound:** `MIX_SONIC_WEIGHT=0` disables only the anchored four-descriptor transition contribution. Experimental `genre_scores_json` can still affect base genre affinity in **both** arms, and diversity remains enabled. This experiment therefore does not isolate classifier genre inference or establish its accuracy. A separate control would require a newly reviewed protocol; no such production change is made here.

## Maintainer decision template — complete before results

The non-runnable template is [`maintainer-decision.template.json`](essentia-evaluation/maintainer-decision.template.json). Its initial state is deliberately:

```json
{
  "status": "PENDING",
  "acceptance_threshold": {
    "status": "PENDING",
    "primary_signal": "explicit_feedback",
    "criteria": [],
    "rationale": null
  },
  "go_no_go": {
    "status": "PENDING",
    "decision": null
  }
}
```

Before any ranking response is collected, the maintainer must copy the template to a disposable run-input location, define supported numeric explicit-feedback-primary acceptance criteria and rationale, mark the threshold/top-level record `PRE_REGISTERED`, and record reviewer/time with `results_seen: false`. Unknown metric paths, malformed operators, and null/nonnumeric values are rejected. Cross-selection Mix Play metrics are reported but deliberately excluded from acceptance-criterion paths. The go/no-go fields must remain `PENDING`/`null`. The harness refuses to run the PENDING template, hashes and preserves the exact pre-results record, and never auto-populates a threshold or decision.

The report evaluates supported criteria as PASS, FAIL, or NOT_MEANINGFUL with actual values, but still leaves go/no-go PENDING. After results, the maintainer must compare the preserved criteria with the report and record an explicit GO or NO-GO, reviewer, date, and rationale in a separate maintainer action referencing the pre-results hash. Editing criteria after seeing results invalidates the evaluation. No threshold is proposed in this report.

## Limitations and pending maintainer inputs

- A small, nonrandom manual sample can support a bounded decision but cannot establish statistically representative whole-Library quality. The maintainer must supply the actual strata, Track IDs, reviewers, dates, and rationale.
- Current explicit feedback is one row per User/Target, not a versioned per-context history. Global holdout removal can change training context for other cases; disjoint occurrences, Track-disjoint history, and anchor/selection checks are enforced, but overwritten history cannot be reconstructed.
- Full Listens and Mix Plays are supporting evidence only, not proof of liking. Cross-selection Mix Plays are not same-context evidence, and Mix Play occurrences are excluded from general Full Listen metrics. Because Mix Play Tracks belong to the selected Mix and that context is excluded from local recommendations, same-context Mix Play Recall/NDCG is not meaningful.
- Existing-binary startup can migrate and update scan/Up Next state in disposable copies. Byte identity is checked before startup and exact logical pool equality afterward; frozen source/snapshot immutability and paused Music scans are checked separately.
- The bounded reviewed-pool result is not a whole-Library ranking result. Production loads all playable rows/stats before exclusions, so large disposable-copy runtime/resource use needs maintainer review; no production-scale run was performed for this report.
- Binary preflight covers only the exact artifact and an empty disposable Music directory. Read-only mounts/permissions and network namespace/firewall controls require actual maintainer verification and recorded evidence; the harness does not independently prove them.
- The earlier MTG model-license conflict and Essentia licensing caveats remain unresolved; see `docs/essentia-batch.md` and ADR-0006. This report grants no commercial or redistribution right.
- No H-design implementation, production enrichment queue, or whole-Library Essentia run is authorized by this PENDING report.

## Harness documentation and tests

See [`docs/research/essentia-evaluation/README.md`](essentia-evaluation/README.md) for the manifest contract, exact command, safety controls, metric definitions, outputs, and test commands. `tests/test_essentia_evaluation.py` contains 29 deterministic fake-ranker tests. `tests/test_essentia_evaluation_app.py` is an opt-in existing-binary test with three fake Tracks and fake Enrichment; it verifies adapter weight effects, scan gates, holdout removal, source/Music immutability, and shutdown without providing quality evidence.
