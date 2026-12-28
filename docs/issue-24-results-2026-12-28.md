# Issue #24 acceptance results — 2026-12-28

Candidate: `e0de6efe27cb82ec92e315ed341a6be27c841b13` (`e0de6ef`), PR #26.

## Maintainer-selected gate

- Valid Track, valid Album, and immediate-fallback click-to-audio threshold: **250 ms** each.
- Measurement: click to the second distinct advancing `timeupdate`.
- Requested Library shape: **59,991 Tracks / 118,680 Media Files**.
- Timing runs were sequential on the disposable loopback Instance. The active Essentia runner and live port 8888 were not used.

## Outcome summary

**The #24 large acceptance gate did not pass.** Failures and unrun scenarios are recorded below rather than being treated as successes.

| Scenario | Result | Evidence |
|---|---|---|
| Current-shape readiness | **PASS** | `wait-ready` completed for 59,991 Tracks / 118,680 Media Files with scanning-time HTTP evidence. |
| Existing production-scale Rust preparation test | **PASS** | The separate documented 58,566 / 118,478 test passed in 113.65 s: scan handoff 75.39 s, Up Next preparation 36.41 s. This is not the maintainer-selected current shape. |
| `REQUIRE_LARGE=1` with current shape | **FAIL — harness limitation** | The existing script refuses every shape except 58,566 / 118,478: `REQUIRE_LARGE=1 requires EXPECTED_TRACKS=58566 and EXPECTED_MEDIA_FILES=118478`. |
| First Track valid click, diagnostic mode | **FAIL — 433 ms > 250 ms** | `browser-first-diagnostic/browser-evidence.json`. |
| Middle Track valid click, diagnostic mode | **FAIL — 456 ms > 250 ms** | `browser-middle-diagnostic/browser-evidence.json`. |
| Last Track valid click, diagnostic mode | **FAIL — 425 ms > 250 ms** | `browser-last-diagnostic/browser-evidence.json`. |
| First Track + Album candidate decoding | **PASS — diagnostic mode** | 50 candidate audio checks passed; prepared status/responses remained unchanged. |
| Logical DB/schema after diagnostics | **PASS** | Before/after databases were byte-identical; no changed tables or schema. |
| Read-only Music | **PASS** | `verify-music` reported no changed files. |

The three timing runs used diagnostic mode (`requireLarge:false`) because the existing final-gate switch is hard-coded to the older shape. They are measurements of the app, **not** a final large-gate pass. Each stopped on its first valid Track threshold assertion.

## Not measured in this run

These are **not passed** and must not be inferred from the results above:

- Valid dedicated-Album click latency.
- Immediate-fallback Track and Album latency. The harness has no fallback-only switch and stops on the first valid Track failure.
- Middle/last candidate decoding and the complete first/middle/last final-gate matrix.
- The current-shape `REQUIRE_LARGE=1` run, large rescan/restart/interruption matrix, and large integrated refill scenario.
- External network-sandbox/process evidence and independent Standards/Spec call-graph reviews.
- Final deployment authorization and post-deployment Spec verification.

Refill, persistence, and the ordinary Firefox suites have separate passing evidence; this list refers only to the uncompleted #24 large integrated run.

## Evidence root

All artifacts are retained under:

```text
/tmp/opencode/issue24-large-e0de6ef/
```

Key files:

```text
anchors.json
evidence/ready/
evidence/browser-first-diagnostic/browser-evidence.json
evidence/browser-middle-diagnostic/browser-evidence.json
evidence/browser-last-diagnostic/browser-evidence.json
evidence/candidate-decode-first-diagnostic/browser-evidence.json
evidence/final-db-comparison.json
evidence/music-after-diagnostics.json
```

## Follow-up direction

1. **#28:** Profile and improve real click-to-audio latency against the maintainer's 250 ms requirement; do not weaken the threshold or the advancing-audio measurement.
2. **#27:** Parameterize the large harness's expected Library shape and add independent fallback/Album execution so one failure does not prevent the remaining measurements from being reported.
3. **#27:** Complete the unrun integrated, sandbox, review, and deployment gates in a later story.
