# Issue #24 — blocked deployment and rollback evidence template

> **DEPLOYMENT IS BLOCKED on the I-plan branch.** Do not execute this template against the live 8888 container, live DB/volume, or real Music Library. It becomes usable only after A+G+B are integrated, B's persistence gate passes, both focused independent **pre-deployment-scoped** reviews are clean, and the maintainer supplies a separate explicit authorization. Independent post-deployment Spec verification is required later for issue closure, not as a circular precondition for deployment. The disposable helper scripts intentionally reject port 8888.

## Authorization and exact candidate

| Field | Required actual value |
|---|---|
| Maintainer authorization identity / timestamp / message or issue comment | **PENDING** |
| Authorized target and port (supplied only by maintainer) | **PENDING** |
| Candidate Git commit and reviewed diff | **PENDING** |
| Integrated A / G / B commits | `c4944e1` / **PENDING** / **PENDING** |
| B persistence-gate evidence | **PENDING** |
| Pre-deployment Standards review commit/scoped result | **PENDING** |
| Pre-deployment Spec review commit/scoped result | **PENDING** |
| Post-deployment Spec verification (required for later issue closure, not this authorization) | **PENDING** |
| Valid/fallback thresholds fixed before measurement | **PENDING** |
| Complete large-Library evidence manifest SHA-256 | **PENDING** |
| Approved maintenance window and rollback owner | **PENDING** |

If any field is PENDING, stop. Do not redeploy merely to repeat the earlier manual deployment described in `HANDOFF.md`.

## Pre-deployment backup and rollback evidence

Use B's merged automation and record its exact commands, versions, raw logs, and exit codes. The I-plan `consistent-copy` helper is not a deployment backup.

| Evidence | Required actual result |
|---|---|
| B script/CLI and candidate commit | **PENDING** |
| Source DB/volume identity and migration version | **PENDING** |
| Backup start/end (UTC), consistency mechanism, versioned backup ID | **PENDING** |
| Backup file SHA-256 and immutable/logical manifest SHA-256 | **PENDING** |
| Enforced immutability/version-protection mechanism, retention, and tamper/replacement test | **PENDING** |
| Protected row counts/content hashes: Library, Track Identity, Full Listens, Playback Sessions, Mixes/Mix Plays, Enrichment, cached Metadata | **PENDING** |
| Prepared-list counts/content/provenance and valid-work reuse manifest | **PENDING** |
| Restore drill on a disposable copy, integrity check, and application health | **PENDING** |
| Rollback image ID/digest and embedded binary SHA-256 | **PENDING** |
| Old-binary compatibility floor and migration restrictions | **PENDING** |
| Rollback drill result, recovered DB manifest, and prepared-list comparison | **PENDING** |
| Named volume preservation proof; no DB delete/recreate step | **PENDING** |
| Read-only Music mount and before/after Music manifest | **PENDING** |

### Same-DB / prepared-list comparison policy

Record the exact tables and fields that must remain identical and every allowed migration or scanner-metadata difference before deployment. At minimum, address:

- `tracks`, `media_files`, `artists`, `albums`, `track_artists` and Track Identity.
- `playback_sessions`, `track_full_listens`, `mixes`, `mix_tracks`, Enrichment, and cached Metadata.
- `up_next_lists`, `up_next_candidates`, current run/provenance, candidate order/scores, `prepared_at`, scanner generation, ranker version, ranking date, input fingerprint/revision, and weights fingerprint.
- Explicit treatment of run IDs, worker tokens, `updated_at`, scan status, schema version, and other fields that B says may legitimately change.

Use consistent offline/backup copies for logical comparisons. A raw SQLite file hash alone is not a logical persistence proof, and equal row counts alone are not a content proof.

## Image and binary identity

Record actual command output; do not copy values from an earlier candidate.

```text
Git commit: PENDING
Cargo.lock SHA-256: PENDING
Host release binary SHA-256: PENDING
Image name/tag: PENDING
Image ID: PENDING
Image repo digest(s): PENDING
Image architecture/platform: PENDING
Binary path inside image: /usr/local/bin/my-buddy-matt
Embedded binary SHA-256: PENDING
Host-vs-embedded binary comparison: PENDING
Dockerfile/build context SHA-256: PENDING
Build log and locked-build result: PENDING
```

For an authorized disposable image inspection, use a unique temporary container name/workspace, `docker image inspect`, `docker create`, and `docker cp` of `/usr/local/bin/my-buddy-matt`, then hash the extracted file and remove only that unique inspection container. Do not start or inspect the live review container for development.

## Deployment and post-deployment evidence

This section is intentionally a checklist, not authorization or a substitute for B's deployment CLI.

| Evidence | Before | After | Raw artifact / result |
|---|---|---|---|
| Authorized container name/ID | PENDING | PENDING | PENDING |
| Image ID/digest and embedded binary SHA-256 | PENDING | PENDING | PENDING |
| Named volume ID and DB identity | PENDING | PENDING | PENDING |
| Migration version | PENDING | PENDING | PENDING |
| Read-only Music mount | PENDING | PENDING | PENDING |
| `/healthz` status/body/hash | PENDING | PENDING | PENDING |
| Library scan state/counts/duration | PENDING | PENDING | PENDING |
| `/api/up-next/status` and prepared samples/provenance | PENDING | PENDING | PENDING |
| Logical DB/protected-content comparison | PENDING | PENDING | PENDING |
| Full Listens / Sessions / Mixes / Enrichment | PENDING | PENDING | PENDING |
| Real browser player status and Queue | PENDING | PENDING | PENDING |
| Server process list / outbound network evidence | PENDING | PENDING | PENDING |
| Rollback owner and rollback readiness | PENDING | PENDING | PENDING |

Capture authorized review pages with status, body SHA-256, timestamp, and candidate identity: `/`, `/library`, `/artists`, `/albums`, a sampled `/artists/{id}`, `/albums/{id}`, `/tracks/{id}`, `/mixes`, any authorized saved `/mixes/{id}`, `/recent`, `/metadata`, and `/credits`. Include browser evidence for Recent, Artist, player status, Full Listen, and the persistent player across HTMX navigation. Do not trigger MusicBrainz recovery, provider refresh, Enrichment import, model download, or whole-Library analysis to make a page look complete.

## Post-deployment independent Spec verification

Complete this phase after the evidence above exists; do not require it retroactively for the authorization that permitted deployment.

| Field | Actual value |
|---|---|
| Independent reviewer / session | **PENDING** |
| Actual deployed commit/image and evidence manifest | **PENDING** |
| Same-DB/prepared-list and review-page conclusions | **PENDING** |
| Findings, resolution, and re-review evidence | **PENDING** |
| Rollback decision if any blocker remains | **PENDING** |
| Final issue #24 closure approval | **PENDING** |

## Rollback record

| Field | Actual value |
|---|---|
| Rollback trigger / decision owner / timestamp | **PENDING** |
| Rollback command from B and raw log | **PENDING** |
| Rollback branch: old-binary same-DB rollback versus backup restoration | **PENDING** |
| Restored backup ID/SHA-256, or N/A with same-DB rationale | **PENDING** |
| Rollback image ID/digest/binary SHA-256 | **PENDING** |
| Compatibility-floor check | **PENDING** |
| Same volume/DB and recovered logical manifest | **PENDING** |
| Prepared-list availability/provenance after rollback | **PENDING** |
| Health/scan/review-page result | **PENDING** |
| Music content/mount verification | **PENDING** |
| Follow-up issue and maintainer sign-off | **PENDING** |

## Offline and worker evidence

Attach the maintainer-approved network sandbox configuration and deny logs, server socket/process snapshots before/during/after, application logs, and browser request logs. Show that no background MusicBrainz worker exists and no automatic MusicBrainz, AcoustID, ListenBrainz, model-download, or other provider request occurs. Explicit user-initiated routes must not be called during acceptance. Browser-only resource evidence is insufficient.
