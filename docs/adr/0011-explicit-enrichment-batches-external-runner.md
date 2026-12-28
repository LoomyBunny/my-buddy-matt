# Explicit Enrichment Batches coordinate an external runner

**Status: Proposed; not effective until maintainer approval.**

H-computed sonic Enrichment uses bounded, Host-selected **Enrichment Batches** with app-owned checkpoints, while analysis remains in an explicitly started external sidecar under ADR-0006. Pending batches never auto-start, one sequential queue runner is active at a time, attempt fences make resume/cancellation safe, and H provides no whole-Library selector, scheduler, or outbound setup. The standalone manual Album/Track pilot and manual sidecar import remain separate explicit paths.

**Considered Options**: an automatic Library-wide background worker was rejected because it hides cost and selection from the Host; in-process Python analysis remains rejected by ADR-0003/0006; an app-only planning UI without runner control was rejected because it could not provide truthful progress, checkpoints, or in-flight cancellation.

**Consequences**: on approval, this supplements ADR-0006 with explicit Host-authorized runner-mediated imports and supersedes only any reading of ADR-0003's Wave 3 wording that requires an automatic Essentia worker; staged/idempotent waves, the external-sidecar boundary, source/hash rules, and one active evaluation remain. The main integrator must reconcile the older ADR texts in that approved change rather than silently overriding them. Production implementation also requires C's pre-registered evaluation and later GO, intended-use licensing approval, D's required integration or an approved deviation, and an approved persistence design with any separately assigned migration. Media Files remain read-only, and no quality threshold or whole-Library run is authorized.
