# Issue #24 — focused independent review templates

**Both reviews are PENDING.** Do not mark either review clean from this template, from a small smoke, or from the author's own inspection. Run the pre-deployment reviews only after A+G+B are integrated and the complete **pre-deployment** candidate evidence exists. Deployment-only criteria remain explicitly PENDING during that phase; they are verified in a separate post-deployment phase and are not waived. Use independent reviewer sessions; no reviewer may be the author of the changes under review.

Common header to copy into each review:

```text
Issue: #24
Review type: STANDARDS or SPEC (choose one)
Review phase: PRE_DEPLOYMENT or POST_DEPLOYMENT_VERIFICATION (choose one)
Candidate commit: PENDING
Review base / merge-base: PENDING
Integrated A commit: c4944e1 (confirm still present)
Integrated G commit: PENDING
Integrated B commit: PENDING
Reviewer identity / independent session: PENDING
Review started / finished (UTC): PENDING
Evidence workspace and manifest SHA-256: PENDING
Commands actually run by reviewer: PENDING
Live container/DB/Music accessed: must be NO for planning review
Final acceptance or deployment executed by reviewer: must be NO unless separately authorized
```

## Independent Standards review request

```text
Perform a focused STANDARDS review of the fixed candidate diff from the recorded
merge-base through the candidate commit, with particular attention to the new
issue #24 harness and its integration with A+G+B. Do not edit files and do not
run the final acceptance gate, deployment, live container, live DB/volume, real
Music Library, whole-Library Essentia, model downloads, or outbound provider
requests.

Standards inputs:
- AGENTS.md, HANDOFF.md safety/ownership rules, GLOSSARY.md vocabulary.
- ADR-0001 read-only Media Files; ADR-0004 no automatic outbound calls;
  ADR-0007 Session/Full Listen/fixed Queue; ADR-0009 persistent prepared Up Next.
- docs/agents/domain.md and the repository's existing script/test style.
- docs/issue-24-acceptance.md and the actual candidate diff.

Check:
1. File ownership and integration boundaries; no unapproved application/shared
   test/migration/deployment edits or interface assumptions for unmerged work.
2. Disposable uniqueness, loopback/port guards, read-only Music, safe cleanup,
   no live 8888 access, no automatic outbound activity, and no destructive DB
   step.
3. Repeatability and correctness of fixture generation, timing methodology,
   request/provenance assertions, SQLite consistent-copy/snapshot/compare logic,
   evidence retention, and failure handling.
4. Whether scripts can produce misleading PASS evidence, hide failures, invent
   thresholds/results, or confuse a functional smoke with final acceptance.
5. Test adequacy and consistent naming/documentation.

Report findings by severity with exact file:line, concrete failure mechanism,
and required correction. Distinguish blockers from non-blocking suggestions.
If clean, say exactly what diff/evidence was inspected; do not infer runtime
Spec acceptance from style alone.
```

### Standards findings and resolution

| ID | Severity | File:line | Finding / failure mechanism | Owner | Resolution commit | Re-review evidence | Status |
|---|---|---|---|---|---|---|---|
| ST-01 | PENDING | PENDING | PENDING | PENDING | PENDING | PENDING | PENDING |

```text
Standards result: PENDING
Remaining blockers: PENDING
Reviewer conclusion and exact inspected commit/diff: PENDING
```

## Independent Spec review request

```text
Perform a focused SPEC review of issue #24 against the fixed integrated
candidate and its actual raw evidence. Do not edit files, fabricate missing
measurements, or run deployment/live resources. A template or a small smoke is
not proof of a large-Library criterion.

Spec inputs:
- GitHub issue #24 acceptance criteria and HANDOFF.md workstream I boundaries.
- A/#21 player contract in docs/playback-api.md and the merged player suite.
- G/#22 and B/#23 merged contracts (both currently PENDING in I-plan).
- ADR-0001/0004/0007/0009 and GLOSSARY.md.
- docs/issue-24-acceptance.md, raw large-Library browser/status/request logs,
  DB/Music manifests, restart/refill/container evidence, complete suite logs,
  and pre-deployment backup/restore/rollback drill evidence. For a
  PRE_DEPLOYMENT review, the authorization and post-deployment evidence are
  explicitly PENDING inputs, not prerequisites.

Check every criterion independently:
1. Exact comparable Library shape and real scan/prepared-list correctness.
2. Valid real click-to-audio measured separately from immediate fallback;
   maintainer thresholds fixed before measurement; raw samples and statistics
   are valid and uncontended.
3. Zero click-path ranking/recommendation work: request evidence, unchanged
   status/cursors/provenance/logical data, and a call-graph trace showing only
   prepared reads. No stateless recommendation fallback or pre-exhaustion work.
4. Queue/context ordering, no repeats/reordering/current-Track restart, Full
   Listen and Recent behavior, and all required player controls.
5. Scan, unchanged rescan/reuse, completed restart, scoring/order/anchor resume,
   G exhaustion-only shared idempotent refill/cancellation/failure/restart, and
   B same-volume container recreation/persistence.
6. Complete Rust/fmt/Clippy/Python/Recent/Artist/player-status/Full
   Listen/browser-smoke/container evidence at the same commit.
7. Pre-deployment consistent backup/restore/rollback drills, compatibility
   floor, field-level comparison policy, and exact reviewed image/embedded-
   binary hashes. POST_DEPLOYMENT_VERIFICATION separately checks same DB and
   prepared lists after deployment, health, scan, persistence, and review pages.
8. No background MusicBrainz worker or automatic outbound provider/model
   requests, supported by server/network/process evidence rather than browser
   logs alone.
9. For PRE_DEPLOYMENT, confirm that deployment remains blocked and authorization
   is still PENDING. For POST_DEPLOYMENT_VERIFICATION, inspect the actual
   maintainer authorization and post-deployment record.

Report each criterion PASS/FAIL/PENDING with evidence paths and the review phase.
Any missing pre-deployment G/B interface, measurement, review, or backup is
PENDING, not PASS. Deployment-only items are PENDING during PRE_DEPLOYMENT and
must not be reported as either PASS or a pre-deployment blocker. Report blockers
with the exact criterion and evidence gap.
```

### Spec criterion results

| Criterion | Result | Raw evidence | Gap / blocker | Resolution commit | Re-review evidence |
|---|---|---|---|---|---|
| Large Library shape and prepared correctness | PENDING | PENDING | PENDING | PENDING | PENDING |
| Valid click latency and zero ranking work | PENDING | PENDING | PENDING | PENDING | PENDING |
| Separate immediate fallback | PENDING | PENDING | PENDING | PENDING | PENDING |
| Scan/restart/resume | PENDING | PENDING | PENDING | PENDING | PENDING |
| Exhaustion-only refill | PENDING | PENDING | G contract/evidence PENDING | PENDING | PENDING |
| Container recreation and persistence | PENDING | PENDING | B contract/evidence PENDING | PENDING | PENDING |
| Complete suites | PENDING | PENDING | PENDING | PENDING | PENDING |
| Pre-deployment backup/restore/rollback drills and comparison policy | PENDING | PENDING | PENDING | PENDING | PENDING |
| Reviewed image/binary hashes and deployment plan | PENDING | PENDING | PENDING | PENDING | PENDING |
| No worker/automatic outbound requests | PENDING | PENDING | PENDING | PENDING | PENDING |
| Independent Standards review | PENDING | PENDING | PENDING | PENDING | PENDING |
| Deployment authorization and post-deployment evidence (expected PENDING in PRE_DEPLOYMENT) | PENDING | PENDING | Deployment blocked | PENDING | PENDING |

```text
Spec result: PENDING
Remaining blockers: PENDING
Reviewer conclusion and exact inspected commit/evidence manifest: PENDING
```

### Post-deployment Spec verification (separate phase)

This phase starts only after explicit maintainer authorization and the authorized deployment. It does not retroactively satisfy a missing pre-deployment review.

| Criterion | Result | Raw evidence | Gap / blocker | Resolution / rollback | Re-review evidence |
|---|---|---|---|---|---|
| Actual maintainer authorization and deployed commit/image identity | PENDING | PENDING | PENDING | PENDING | PENDING |
| Same DB, protected content, and prepared lists after deployment | PENDING | PENDING | PENDING | PENDING | PENDING |
| Health, scan, persistence, player, and review-page evidence | PENDING | PENDING | PENDING | PENDING | PENDING |
| Offline/network/worker evidence on the deployed Instance | PENDING | PENDING | PENDING | PENDING | PENDING |
| Final issue #24 closure decision | PENDING | PENDING | PENDING | PENDING | PENDING |

```text
Post-deployment Spec result: PENDING
Reviewer / independent session: PENDING
Actual deployed commit and evidence manifest: PENDING
Remaining blockers / rollback decision: PENDING
```

## Final review closure

Both pre-deployment reviewers must re-review every resolution at the new candidate commit. Record clean **pre-deployment-scoped** reviews before requesting deployment authorization. A clean Standards review does not substitute for Spec acceptance, and neither review authorizes deployment by itself. After authorized deployment, independent post-deployment Spec verification must record the actual evidence; any blocker reopens review and the rollback decision. Issue #24 closes only after both phases are complete.
