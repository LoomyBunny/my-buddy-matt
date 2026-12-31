# Issue #33 similarity audit

- **Baseline:** `94ddac8e92138863bcb80ace04e07db7fdbdc95d` (`origin/main`)
- **Branch:** `agent/issue-33-similarity-audit`
- **Spec:** GitHub issue #33 and its closed children #34–#38
- **Status:** focused fixes implemented locally; larger ranking and evaluation policy decisions remain pending

## Fixes in this branch

1. **Avoid duplicate raw embedding storage in SQL.** New imports replace `mean_embedding` in `provenance_json` with its BLOB byte count and SHA-256. The dedicated 5120-byte BLOB remains authoritative, and the resumable sidecar retains the original Enrichment payload. Summary provenance uses the same helper.
2. **Correct the persistent-footprint documentation.** The original #33 estimate corresponds to one compact summary copy. Applying the fixture sizes uniformly to compact SQL plus the indented resumable sidecar gives a **scenario estimate** of **15,610,527,225 bytes (about 15.61 GB decimal)** across 59,931 Tracks. This is not a measured Library minimum or total: descriptor counts and Python/Rust serialized bytes can vary, and the scenario excludes embeddings, other sidecar content, SQLite overhead, and old-source sidecars. It is not authorization for a whole-Library Enrichment run.
3. **Reconcile deployment with the same-container Enrichment service.** The standard deployment example now includes the read-only `/opt/essentia` mount and documents an explicit app-only alternative. Persistence-only drills default to `ENRICHMENT_ENABLED=0`, including the `fixture` command path, with an explicit override for a separately reviewed runtime/inference drill.
4. **Forward documented Mix configuration through Compose.** `docker-compose.yml` now passes every documented `MIX_*` variable through from the environment or Compose `.env`, preserving the merged defaults.
5. **Count valid zero-valued summary scalars correctly.** The evaluation harness now distinguishes numeric zero from missing data during coverage and pair-comparability checks and records the actual finite scalar value.
6. **Cover combined scoring directly.** A SQL-backed integration test uses conflicting embedding and summary preferences and proves that the combined response includes both independent contributions. Its Tier 2 fixture uses MFCC/chroma/spectral weights and zero rhythm weight, matching the parent issue's listed signals.
7. **Keep required tooling usable.** A targeted Clippy allowance records the pre-existing eight-argument fill-loader exception; no ranking behavior changed.

## Findings deliberately not changed without a separate decision

### Daily Mix membership and ADR-0006

Daily ranking truncates by base score before anchored similarity, and the short-pool fill query uses SQL `LIMIT`. New signals can reorder that subset but cannot bring every highly similar Track into membership. This conflicts with ADR-0006's statement that all available Tracks are loaded without SQL-side `LIMIT` and that combined scoring influences membership.

The first audit draft expanded the pool only for opt-in similarity, but review showed that this also risked changing positive-feedback behavior and required Daily-specific quality evaluation and large-Library cost review. That expansion was reverted. A follow-up must preserve default and positive-feedback behavior, resolve the ADR exception explicitly, and evaluate Daily membership rather than only the stateless endpoint.

### Prepared Up Next and the player Queue

Prepared `local-up-next-v3` lists contain base scores and do not evaluate request-specific embedding/summary transitions. The player uses those prepared lists, while the harness evaluates stateless `local-mix-v1`. A stateless result therefore does not establish prepared-Queue quality. Changing that contract requires a separate ranker-version, validity, storage, and playback design.

### Summary analyzer compatibility

Production summary scoring does not currently require matching analyzer name/version, so mixed-version descriptors can be compared. An exact-equality gate was drafted but reverted: the compatibility unit (Essentia version versus summary-format version), neutral fallback, and Enrichment refresh policy need explicit approval, especially while no whole-Library Enrichment run is authorized.

### Evaluation contract and manual preferences

The harness treats equal response scores as manual ties even though greedy positions use different previous-Track contexts. It also silently normalizes omitted similarity weights and restricts the combined tiers to a sum of 1.0 while production accepts independent coefficients. These are real evaluation-policy concerns, but changing them alters v1 manifest/decision/report semantics. They were reverted pending a versioned evaluation-contract decision; the zero-value correctness fix is independent and retained.

### Weight defaults and Tier 2 contents

The parent says all new weights default to zero, while merged #37 gives the four summary subweights defaults of `0.25`; ADR-0012 also records unchanged default weights. The parent lists MFCC/chroma/spectral for Tier 2, while #37 additionally supports rhythm. The merged behavior was retained. Any zero-default migration or exact preset including/excluding rhythm requires an explicit spec and ADR decision rather than a silent override.

### Cache and source-staleness policies

Ordinary Daily cache hits intentionally preserve an existing page across ranking-input revisions, including Enrichment imports; changing that policy needs a separate stability/invalidation decision. ADR-0006 also explicitly documents that same-ID, in-place content replacement is not detected by the Enrichment selector. Neither policy was changed in this audit.

### Persistent budget and real evidence

Resumable sidecars and compact SQL rows both remain necessary under the current design, so the revised footprint needs maintainer budget approval before any whole-Library run. Real recommendation-quality evaluation, pre-registered thresholds, manual listening, production GO/NO-GO, and the opt-in existing-binary adapter remain PENDING. Persistence-only drills now disable Enrichment by default and therefore do not validate its startup path; a separate reviewed runtime-mounted drill is required for that evidence.

## Verification

All checks used disposable fixtures. No live DB, Media Files, outbound requests, deployment, real inference, listening assessment, or whole-Library run was used.

- `python3 -m unittest tests.test_essentia_evaluation -v`: **41 passed**.
- `python3 -m unittest tests.test_persistence_rehearsal tests.test_deployment_config -v`: **11 passed**, including the `fixture` command-path opt-out regression.
- `timeout 10s cargo test --lib`: **99 passed**.
- `timeout 10s cargo test --test app_shell enrichment_import -- --test-threads=1`: **2 passed**, 56 filtered out.
- `timeout 10s cargo test --test embedding_similarity --test summary_similarity`: **7 passed** after the shared test-helper refactor.
- Targeted Clippy for the library and similarity/`app_shell` targets with `-D warnings`, capped at 10 seconds: **passed**.
- `cargo fmt --check`, Python compilation, and `git diff --check`: **passed**.
- `tests.test_essentia_evaluation_app`: **skipped**, because `MY_BUDDY_MATT_TEST_APP_BINARY` was not supplied. No real-binary or real-data claim is made.

**Measured reduced gate:** approximately **4.7 seconds wall time** using the shared build cache and parallel independent groups. The slowest initial group took 3.91 seconds (41 Python evaluation tests in 3.91 seconds, 11 deployment/persistence tests in 0.20 seconds, and 106 Rust library/similarity tests in 2.63 seconds, run concurrently); the 2 targeted HTTP tests took 0.58 seconds and Clippy took 0.21 seconds. All 160 tests passed.

**Excluded non-qualifying evidence:** a 120-second run completed 163 tests with one production-scale test ignored, but the approval request did not establish the separate large user/data impact required by `AGENTS.md`. That run is **not relied on** as verification or deployment evidence, and no further long run was performed. The 15.61 GB fixture-based scenario was not used as retroactive justification. The evidence above consists only of fresh checks individually capped at 10 seconds.
