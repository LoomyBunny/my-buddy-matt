# Essentia Enrichment starts beside the app in the same container

**Status: Accepted by maintainer request on 2026-12-29.**

ADR-0003/0006/0011 previously kept Essentia outside the app container and prohibited an automatic whole-Library worker. The maintainer has now explicitly requested startup Enrichment in the same container, superseding those location and automatic-start restrictions. The source/hash validation, loopback import, read-only Media File, pinned-model allowlist, and no-outbound-setup contracts remain in force.

## Decision

The image entrypoint supervises two processes in one container: the Rust app and one Essentia service. The service waits for app health and for the initial Library scan started by that same app process, then invokes one automatic batch. It does not poll for more work or restart a finished batch; a later container start performs a new selection.

Automatic mode selects only Tracks with no `track_enrichment` row. Any existing row counts as scanned, including a stale row or one whose scanner-cached hash is null, so container restarts do not reanalyze those songs. The runner rechecks after analysis, and automatic imports carry `require_absent: true`; the app repeats the check in its immediate write transaction and returns HTTP 409 rather than overwriting a competing row. Explicit Album/Track runs remain the deliberate reanalysis path. Sidecars and resumable state persist under `/data/enrichment/output`; an interrupted import can therefore resume without repeating inference.

Python 3.12 and FFmpeg are image dependencies. The pinned Essentia Python packages and model artifacts remain outside the repository and distributed image, mounted read-only at `/opt/essentia`. Host operating-system directories, the repository, and the Docker socket are not mounted. `ENRICHMENT_ENABLED=0` or `/data/enrichment/opt-out` disables the service, with opt-out latched until the next container start. Invalid configuration, spawn errors, missing runtime artifacts, and scan failures do not stop the app.

## Consequences

New Media Files added while a container remains running wait for a later container start or an explicit batch. Startup Enrichment can perform substantial CPU and I/O work after Library discovery; its logs and structured report are under `/data/enrichment`. The existing Essentia AGPL and conflicting MTG model-license caveats are unchanged: this decision is for the maintainer's local, noncommercial Instance and does not grant redistribution, production, or commercial rights.
