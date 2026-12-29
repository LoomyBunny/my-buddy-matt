# Next-tasks handoff — parallel execution plan

Date: 2026-12-27
Code/deployment base: `2b806d11bc64f20ba0417ae23037fb398cadc5ca` (plus this handoff document)

> **Procedure update — 2026-12-29:** The long `scripts/persistence_rehearsal.py` drill is no longer part of routine development deployment. Follow `docs/persistence-deployment.md` for direct container replacement and short, direct checks. Checks over 10 seconds need explicit maintainer approval and a large, direct impact. Deep rehearsals are optional only for approved high-risk schema/persistence work. Issue-specific historical gates below are not routine deployment procedure.

## 1. Current state — last verified

### Application and data

- Live container: `my-buddy-matt-nas`, port `8888`.
- Live image: `my-buddy-matt:candidate-2b806d1`.
- Previous container preserved stopped as `my-buddy-matt-nas-pre-2b806d1`.
- Live migrations: **1–16**.
- Library: **59,931 Tracks**, **118,560 Media Files**, **58,607 playable/scored Tracks**.
- Listening history at the deployment check: **19 Full Listens**, **1 Playback Session**.
- Essentia Enrichment: **16 Tracks**, all from Rammstein — *Volkerball (Live)*, Album **6355**.
- Normal Library scan: **completed**.
- Prepared Up Next: **completed** for all 59,931 Tracks; 58,607 playable/scored.
- No Essentia batch process was running at the last check. There is no automatic whole-Library audio-enrichment worker.

### Measured performance

- Latest normal Library scan: **27.5 s** for 118,607 discovered entries.
- Initial prepared-Up-Next run: **34.6 s**.
- Live `/metadata`: approximately **1.58 s**.
- Prepared read for Track 14302: **25 candidates in approximately 1.4 ms**.
- Volkerball Essentia pilot: 16 Tracks / 72.98 audio minutes, 158.18 s measured analysis time, **9.89 s/Track average**.
- Sequential whole-Library Essentia extrapolation: **about 161–175 hours / 6.7–7.3 days**; use **6–8 days** for planning, not as a guarantee. This covers one Preferred Media File per playable logical Track, not every encoding.

### Important product gap

`static/app.js` still calls `/api/recommendations/local` when constructing the player Queue. The prepared HTTP API is fast, but the player does not use it yet. **Issue #21 remains the highest-priority product task.** Do not claim that the old stateless click path is fixed.

### Verification at the base commit

- 158 Rust tests passed; one production-scale test ignored.
- 10 Python Essentia-runner tests passed.
- Clippy with warnings denied and formatting passed.
- Real Firefox smoke test passed, including feedback without playback interruption.
- Candidate upgrade and rollback rehearsals passed on disposable database copies.

### Local Git and deployment artifacts

- Seven implementation commits were local on `main` before this handoff; they had not been pushed.
- Deployment evidence: `/tmp/opencode/my-buddy-matt-deploy/DEPLOYMENT.md`.
- Rollback script: `/tmp/opencode/my-buddy-matt-deploy/rollback.sh`.
- Essentia pilot report: `/tmp/opencode/essentia-live/output/batch-report.json`.
- `/tmp/opencode` is temporary. Issue #23 must turn the manual backup/deployment process into durable, repeatable repository documentation and automation.

## 2. Non-negotiable safety rules for every workstream

1. **Never use the live database or live container for development tests.** Use disposable copies under `/tmp/opencode` and a separate port.
2. Mount Music read-only. Never retag, move, delete, or normalize Media Files.
3. Branch from the same reviewed checkpoint in an isolated worktree. Do not commit directly to `main` and do not push workstream branches without maintainer approval.
4. The main integrator owns `src/lib.rs`, `src/routes.rs`, `templates/base.html`, `Cargo.lock`, and migration-number assignment. Agents should provide self-contained modules and exact integration instructions where possible.
5. Do not add a migration without an assigned number. Reservations below prevent collisions; they are not permission to change schema unilaterally.
6. No automatic MusicBrainz, AcoustID, ListenBrainz, model-download, or other outbound activity. Real Essentia setup/inference requires an explicit maintainer action.
7. Preserve Track Identity, Full Listens, Playback Sessions, Mix Plays, saved Mixes, and existing Enrichment unless a task explicitly specifies a reviewed migration.
8. Each agent must run relevant tests, `cargo fmt`, and Clippy with warnings denied; run browser suites for player/UI changes. Return files changed, test evidence, limitations, and integration instructions.

## 3. Maximum-parallel wave plan

### Wave 0 — main integrator checkpoint (short; not parallel)

- Confirm the working tree and reviewed base commit.
- Decide whether to push the seven implementation commits or create an integration branch/tag for agents to use.
- Create isolated worktrees from that same checkpoint.
- Assign the file ownership and migration numbers below.
- Record that high-risk live deployments require an approved backup/rollback gate; routine development updates follow the current direct, short-check procedure.

### Wave 1 — five independent implementation workstreams + two planning workstreams

| ID | Workstream | Start now? | Dependency / scope |
|---|---|---|---|
| A | **#21 — player uses prepared Up Next** | **Yes** | Highest product priority. Own player/Queue behavior and its browser tests. |
| B | **#23 — repeatable persistence/deployment automation** | **Yes** | Independent scripts, documentation, and new persistence tests. High-risk live deployments require this gate or an equivalent approved rehearsal; routine development updates use the direct, short-check procedure. |
| C | **Essentia recommendation-quality evaluation** | **Yes** | New evaluation harness and research report only; no production ranking changes and no whole-Library run. |
| D | **Metadata review/correction vertical slice** | **Yes** | New source-aware correction workflow linked from `/metadata`; reserve migration **0017** if needed. |
| E | **#8 — incremental container build performance** | **Yes, optional infrastructure** | Independent Dockerfile/build documentation work; do not change application behavior. |
| G-plan | **#22 — refill contract planning** | **Planning only** | Write the state/cancellation/idempotency contract. Implementation waits for A. |
| I-plan | **#24 — large-Library acceptance harness planning** | **Planning/harness only** | Prepare measurements and browser scenarios. Final player gate waits for A + G + B. |

These workstreams have separate primary outputs and can run simultaneously. The main integrator must still merge them sequentially and resolve shared-file integration.

### Wave 2 — after the first integrations

| ID | Workstream | Unblocked by |
|---|---|---|
| G | **#22 — implement exhaustion-only refill** | A’s player/Queue contract is merged. |
| F | **#18 — stabilize scan-startup timing test** | Prefer after A to avoid `tests/app_shell.rs` conflicts; use deterministic synchronization, not a weaker assertion. |
| H-design | **Explicit enrichment queue/UI design** | D’s correction/coverage contract is clear. Implementation additionally waits for C’s quality decision. Reserve migration **0018** only if approved. |
| I | **#24 — finalize acceptance harness** | A and G interfaces are stable; B’s persistence gate is available. |

### Wave 3 — gated completion

- Run **#24** end-to-end only after A + G + B are integrated: real-browser click-to-audio, fallback, scan, restart, resume, exhaustion/refill, container recreation, full Rust/Firefox suites, and independent Standards/Spec review.
- Implement **H** only if C produces a maintainer-approved quality decision and D’s metadata contract is integrated.
- Start a whole-Library Essentia run only as a separate, explicit maintainer action after H exists, a fresh backup exists, and the expected multi-day cost is accepted.

## 4. Workstream specifications and ownership

### A — #21: Start Playback Sessions from prepared Up Next lists

**Goal:** valid prepared data starts audio immediately; the click performs no ranking or recommendation construction.

**Acceptance:**

- Track, Candidate, saved-Mix, Track-detail, and Replay controls use prepared data or immediate fallback.
- Album/Mix context order is preserved before prepared candidates.
- Missing/stale data falls back immediately: a Track plays alone; Album/Mix plays only its existing context.
- Zero click-path ranking/recommendation requests with valid prepared data.
- Existing Queue entries never reorder after Full Listens; no Track repeats within a Session.
- Browser tests prove immediate playback, fallback, and unchanged Full Listen/Recent behavior.

**Primary ownership:** `static/app.js`, player browser scripts, and narrowly scoped player tests. Avoid ranking changes in `src/mixes.rs`.

### B — #23: Preserve database and processing state across updates

**Goal:** turn the successful manual rehearsal into repeatable repository automation and documentation.

**Acceptance:**

- Idempotent migrations preserve Library, identity, history, Mixes, Enrichment, cached Metadata, and prepared lists/provenance.
- Upgrade rehearsal on a copy of the large DB proves content preservation and valid-work reuse.
- Container stop/recreate/restart with the same named volume preserves all application and processing state.
- Backup, restore, and rollback drills prove recovery and state the old-binary compatibility floor.
- Documentation covers volume, migration, backup, verification, and rollback; no step deletes/recreates the DB.
- Automated tests prove idempotency and preservation, not merely startup.

**Primary ownership:** new deployment/persistence scripts, `docs/`, and new test files. Do not alter the live volume. Use self-contained, checkpointed backups and immutable verification for backup files; the first manual drill exposed why this matters.

### C — Essentia recommendation-quality evaluation (new work item)

**Goal:** decide whether audio Enrichment improves recommendations enough to justify multi-day processing.

**Method:**

- Create a small representative, manually reviewed sample across genres; Volkerball alone is not representative.
- Use identical DB copies and candidate pools. Compare `MIX_SONIC_WEIGHT=0` against the current sonic configuration without changing production ranking code.
- Keep explicit feedback as the primary quality signal. Held-out Full Listens and context-scoped Mix Plays are supporting evidence, not proof of liking.
- Report Recall@25/NDCG@25 where meaningful, Artist diversity, Library coverage, missing-data behavior, and manual preference results.
- Separate low-level descriptors (BPM/key/energy/loudness) from experimental 87-class genre inference.
- Record the evaluation date, ranker/config versions, model hashes, sample construction, and limitations.

**Go/no-go:** the maintainer must record the acceptance threshold and decision before any whole-Library run. Do not invent a threshold after seeing results.

**Primary ownership:** new evaluation scripts and `docs/research/` reports. No production ranking edits in the first pass.

### D — Metadata review/correction vertical slice (new work item)

**Goal:** turn `/metadata` findings into safe, visible corrections.

**Acceptance:**

- Review missing/conflicting core tags, genres, identifiers, and Enrichment from the coverage page.
- Store corrections with source, raw value, normalized value, User, and timestamp.
- Preserve original Media Files and existing identity/history. Missing data remains neutral.
- Do not silently merge/split Tracks, Artists, or Albums; identity changes require a separate explicit design.
- Coverage and recommendations use the corrected data according to a documented policy.
- Tests cover provenance, conflicts, idempotency, restart, and protected-table preservation.

**Primary ownership:** `src/metadata_coverage.rs`, `templates/metadata_coverage.html`, a new correction module/template, and migration **0017** if assigned. Main integrator wires shared routes/navigation.

### E — #8: Improve incremental compile/container build time (optional)

**Goal:** faster source-only iteration without changing runtime behavior.

**Acceptance:** dependency layers are reused for source-only edits; clean and warm builds are documented and verified; locked builds and multi-architecture publishing remain intact.

**Primary ownership:** `Dockerfile`, `Dockerfile.buildkit`, build documentation, and build workflows. No Library, playback, Metadata, or ranking changes.

### F — #18: Stabilize scan-startup acceptance

Replace wall-clock fragility with deterministic scan-state synchronization while preserving the assertion that HTTP remains available during scanning. Schedule after A or assign a separate test file to avoid conflicts.

### G — #22: Prepare more Up Next candidates only at exhaustion

**Implementation starts after A.** No preparation before exhaustion; at most one shared refill per Session; deterministic append-only candidates; no current-Track/Queue reordering; cancellation on new selection/reload; restart-safe provenance; visible failure without request loops or outbound calls.

### H — Explicit enrichment queue/UI (new work item; gated)

Design may proceed in Wave 2. Implementation requires C’s quality decision and D’s metadata contract.

Required capabilities: explicit Album/Track selection, no silent whole-Library mode, bounded batches, progress/ETA from measured durations, resumable checkpoints, cancellation, structured per-Track failures, source/model provenance, and coverage reporting. Migration **0018** is reserved only if approved.

### I — #24: Large-Library integrated acceptance and deployment gate

A candidate container was already deployed manually at this base, but #24 remains open until the complete workflow is proven. Final gate requires A + G + B; do not redeploy merely to repeat the earlier manual step. Measure real click-to-audio and fallback separately on the large Library; prove scan/restart/resume/refill/container recreation; run all Rust and Firefox suites; obtain independent Standards and Spec reviews; record backup, image/binary hashes, health, persistence, and review-page evidence for the next reviewed build. No background MusicBrainz worker or automatic outbound requests.

## 5. Integration order

1. **Checkpoint:** main integrator establishes the common base and worktrees.
2. **Independent merges:** B, D, E, and C’s evaluation harness may integrate independently after review. A should be prioritized for product impact.
3. **Playback contract:** merge A, then implement/merge G. Merge F before final acceptance if it touches shared tests.
4. **Persistence gate:** high-risk live deployments require B or an equivalent approved manual rehearsal; routine development updates follow the direct, short-check procedure instead.
5. **Final playback gate:** run I/#24 after A + G + B.
6. **Enrichment decision:** review C with the maintainer. Only an approved result unblocks H implementation.
7. **Whole-Library action:** separate explicit maintainer decision after H, fresh backup, and acceptance of the estimated multi-day cost.

## 6. Generic agent assignment template

```text
Work in the assigned isolated worktree on <workstream ID and title>.
Read HANDOFF.md, AGENTS.md, and the linked GitHub issue where applicable.
Your primary file ownership is <files>. Do not edit shared integration files or use the live DB/container.
Use disposable DB copies and read-only Music mounts. Make no outbound requests.
Implement the acceptance criteria, run relevant tests/fmt/Clippy/browser checks, and commit on your workstream branch.
Return: files changed, test evidence, limitations, and exact main-integrator instructions.
```

## 7. Immediate recommendation

Start **A, B, C, D, and E now** in five worktrees, with **G-plan and I-plan** as read-only/planning tasks. Merge A first for user-visible impact, then G. Do not start whole-Library Essentia enrichment until C and H pass their gates.
