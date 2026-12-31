# Similarity evaluation harness — implementation complete, real evaluation PENDING

**Report status: PENDING.** Issue #38's harness extension is implemented and covered by deterministic fake-data tests. No real recommendation-quality evaluation, acceptance threshold, listening assessment, or production GO/NO-GO decision has been produced.

## Implemented comparison

`scripts/essentia_evaluation.py` version 1.1.0 retains the original `off` control and adds three experimental configurations against the `current` baseline:

| Arm | Transition | Embedding | Summary | Role |
|---|---:|---:|---:|---|
| `off` | 0 | 0 | 0 | Original no-transition control |
| `current` | `sonic_current` | 0 | 0 | **Baseline: current transition only** |
| `embedding` | `sonic_current` | `embedding` | 0 | Baseline plus embedding similarity |
| `summary` | `sonic_current` | 0 | `summary` | Baseline plus summary similarity |
| `combined` | `sonic_combined` | `embedding` | `summary` | Tiered combined configuration |

The evaluation-only defaults are transition `0.15`, embedding `0.60`, and summary `0.25` for `combined`; their sum must be `1.0`. Summary MFCC/chroma/spectral/rhythm subweights default to `0.25` each. These values do not change production defaults, which remain opt-in at zero for embedding and summary.

Every arm starts from the same frozen SQLite snapshot and byte-identical held-out copy before application startup. Every response must return the same reviewed candidate set. The adapter explicitly sets all sonic, embedding, summary, and summary-subweight environment variables for every child, including zeroes, so parent-environment settings cannot contaminate an arm.

## Evidence and decision contract

Reports include, for every arm:

- explicit-feedback Recall@25 and NDCG@25, with experimental-minus-current deltas;
- supporting Full Listen and Mix Play metrics, kept separate from primary evidence;
- Artist/Album diversity and adjacent same-Artist pairs;
- manual Track-pair listening preferences and paired outcomes;
- low-level, embedding, and MusicExtractor summary input coverage and missingness, plus anchor/candidate pair comparability for model hashes and vector shapes;
- equal-score manual ties reported separately from decisive preference rates.

Before any ranking response is collected, the maintainer must preserve a hashed decision containing at least one explicit-feedback quality criterion and one `arms.<arm>.manual_preferences.preferred_higher_rate` criterion for each experimental arm. The harness refuses to run without them. It generates **GO** only when every criterion passes, **NO-GO** when any fails, and **PENDING** when evidence is not meaningful and none fails. This recommendation is not the maintainer's decision: `decision.go_no_go` remains PENDING until separate review.

Manual comparisons are Track-level judgments, not blinded arm-level A/B tests. Fake preferences and metrics are test evidence only.

## Issue #38 acceptance status

| Acceptance criterion | Harness status | Real-run status |
|---|---|---|
| At least three configurations against current-transition baseline | Implemented: embedding, summary, combined | PENDING |
| Baseline, +embedding, +summary, +combined tiers | Implemented and recorded per arm | PENDING |
| Recall@25/NDCG@25, Artist diversity, manual listening assessment | Implemented in JSON and Markdown reports | Real metrics and listening PENDING |
| Threshold documented before evaluation | Enforced by validated, hashed pre-registration | Actual maintainer thresholds PENDING |
| Report recommends GO/NO-GO | Generated from frozen criteria, distinct from maintainer decision | Real recommendation PENDING |
| No production ranking changes for #38 | #38 edits are limited to harness, tests, and documentation; existing #36/#37 signals are evaluation inputs | No production enablement authorized |

## Verification and remaining maintainer inputs

Verification on 2026-12-30:

- `python3 -m unittest tests/test_essentia_evaluation.py -v`: **40 tests passed** using disposable deterministic fake data, including regressions for pre-0020/0021 schemas, equal-score ties, invalid scores, mismatched models/vector shapes, float32 HPCP conversion, sonic-only missing-data checks, and independent weight/order expectations.
- Python compilation passed for the harness and both evaluation test modules.
- `tests/test_essentia_evaluation_app.py` compiled but was **skipped** because no existing binary was explicitly supplied through `MY_BUDDY_MATT_TEST_APP_BINARY`.
- No live DB, real Music, model inference, outbound request, deployment, whole-Library run, or real listening assessment was used.

A real run still requires the maintainer to supply a representative reviewed sample, an existing binary containing the reviewed #36/#37 scoring code, current embedding/summary Enrichment, actual effective weights, pre-registered numeric thresholds, manual Track-pair listening judgments, and read-only Music/network-isolation evidence. The runbook is [`docs/research/essentia-evaluation/README.md`](essentia-evaluation/README.md); its templates remain non-runnable until those inputs are supplied.
