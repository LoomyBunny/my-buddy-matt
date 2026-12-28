# Explicit Enrichment Queue and UI design

**Status: design only; implementation and real inference are not authorized.** The reviewed base is `a5c4499`. D's per-User correction/coverage contract is integrated there; the remaining shared ranking-wiring limitation is stated in §1.3. C's [recommendation-quality evaluation](research/2026-12-27-essentia-recommendation-quality-evaluation.md) is **PENDING**: no real evaluation has run, its acceptance threshold is PENDING, and its go/no-go decision is PENDING. This document proposes no quality threshold and does not authorize production code, a migration, real Essentia setup/inference, or a whole-Library run.

No migration number is assigned by this design. In particular, **migration 0018 is not approved or assigned** and no physical schema is assumed below. “Record” and “manifest” name logical ownership and behavior, not a proposed SQL layout.

## 1. Decisions and boundaries

### 1.1 Canonical model

The glossary defines **Enrichment Queue**, **Enrichment Batch**, and **Enrichment Batch Item**. They are unrelated to the client-held **Playback Queue**: browsing, creating, canceling, or reloading an Enrichment Queue page never changes playback.

An Enrichment Batch has one frozen, explicit selection and at most 25 requested Track IDs. Twenty-five is an initial **operational safety bound**, not a quality-acceptance threshold; the maintainer must ratify it with the design. A selection larger than 25 is rejected in full, never truncated or silently split. An Album containing more than 25 Tracks therefore requires the Host to make smaller explicit Track selections.

At most one H batch may be `running` or `canceling` on an Instance, and its runner is sequential with at most one in-flight Track. Other explicitly created batches may be `pending`, but finishing one batch never starts the next. Queue order is display/history order, not a dispatch promise; the Host explicitly chooses each pending batch. The separate manual pilot is outside H's lease limit, so its import is handled as a concurrent existing-Enrichment change rather than pretending H controls it. There is no Library-wide selector, “select all” shortcut, scheduler, startup worker, or automatic chain of batches in H.

### 1.2 Ownership and approval

| Actor | Owns / may do | Must not do |
| --- | --- | --- |
| **Host** | Own the Library and computing budget; explicitly select, create, start/resume, and cancel Enrichment Batches; operate the external runner; review failures and coverage. | Delegate another User's corrections, silently replace unreviewed existing Enrichment, or treat a review note as analyzer output. |
| **Member / other User** | Keep their own **Metadata Corrections** and **Effective Metadata** under D's contract. | Create, start, resume, cancel, or administer Host Enrichment Batches in the initial H surface. |
| App | Own persistent batch/item state, capability checks, checkpoints, validated Enrichment imports, coverage reads, and ranking-input invalidation. | Run Essentia in the web process, write Media Files, contact providers, or start pending work on its own. |
| External runner | Execute explicitly authorized local analysis outside the app container; hash read-only sources and pinned artifacts; supervise analyzer child processes; report measurements and structured outcomes through loopback APIs. | Write the app DB directly, download models, make provider requests, choose replacement sources, or import without a current attempt fence. |
| Maintainer | Pre-register C's criteria, record GO/NO-GO, approve H, physical persistence and any required migration number, approve real setup/inference and intended licensing use, and make any separate whole-Library decision. | Delegate those approvals to the queue, the runner, or this document. |
| Main integrator | Wire the self-contained future module/router and own shared files and migration-number assignment. | Infer schema or migration approval from this design. |

The current single-Host application must retain D's warning that form-supplied User IDs are not authentication. All current Host administrative routes, including future H browser routes, remain trusted-Instance-only until real authentication exists; an expected-authority header check is not user authentication. Before Members receive any queue visibility, a separate authorization design must define read access; H grants them no administrative capability.

### 1.3 Integrated D baseline and remaining ranking wiring

At `a5c4499`, migration 0017, append-only per-User corrections, correction/coverage routes and templates, Effective Metadata policy APIs, correction provenance/idempotency, and correction-write ranking-input invalidation are integrated. The shared recommendation/cache/prepared-list calls listed in [D's integration limitations](metadata-corrections.md#recommendation-and-cache-wiring-required-before-claiming-corrected-ranking) are **not** integrated: at this base, `apply_to_recommendation_tracks`, `apply_to_playable_tracks`, effective profile-count functions, and `correction_fingerprint` have definitions and tests in `metadata_coverage/corrections.rs`, but no production callers in `mixes.rs`, `feedback.rs`, or `up_next`. Corrected coverage is live; corrected ranking is not claimed.

H production implementation requires either completion of that shared D wiring or a maintainer's written, reviewed deviation accepting the documented scanner-based ranking limitation. H itself does not silently wire ranking, and either choice preserves the per-User note/identity/saved-Mix boundaries in §6.

### 1.4 External-sidecar control plane

H preserves ADR-0006 rather than moving Python/Essentia into the Rust container:

1. A Host GET of a selection URL has no side effects and renders the expanded Tracks, existing Enrichment, approved runner manifest/expected fingerprint, and replacement consequences for review. The create POST revalidates that review snapshot; any change returns a fresh review instead of creating under stale consent. Creation saves only a `pending` batch.
2. A separate Host action revalidates the approved manifest and issues a short-lived, single-use runner credential, displaying the exact external command once. This action still starts no analyzer.
3. The Host explicitly runs that command on the host. The runner authenticates to the app API, presents its actual worker/artifact evidence and fingerprint, and atomically exchanges the credential for a lease. Only exact equality with the batch's expected fingerprint and a valid lease change it to `running`.
4. The runner analyzes one Preferred Media File at a time and sends durable checkpoints, measurements, imports, and failures to the app. The app, not the runner, commits active **Enrichment**.
5. Browser status polling reads persistent state only. It never leases work, starts a runner, downloads an artifact, or makes an external request. Runner HTTP is restricted to a Host-published loopback authority by the deployment listener/firewall/namespace; §3.3 distinguishes that external control from what the current app can verify.

The existing standalone `scripts/essentia_batch.py` pilot and manual `POST /api/enrichment/import` remain separate explicit tools. The current pilot cannot claim H's UI cancellation or app-owned checkpoint behavior; a future queue worker must add those controls and reuse the pilot's validated analyzer/sidecar primitives rather than weakening them.

## 2. Explicit selection contract

A create request contains exactly one of:

- one explicit `album_id`, expanded in Track ID order in one SQLite read snapshot; or
- one or more repeated explicit `track_id` values in the Host's submitted order.

Mixed Album/Track selectors, an empty selection, duplicate Track IDs, more than 25 requested/expanded items, an unknown Album ID, or an unapproved/unknown runner manifest rejects the whole request before a batch is created. Duplicate IDs are not silently deduplicated. A syntactically valid but unknown Track ID remains a requested item with a structured `track_not_found` failure, so the report accounts for every requested ID; it never substitutes a fuzzy match.

Creation freezes the explicitly selected approved `runner_manifest_id`, its expected canonical `analysis_fingerprint`, and its worker/analyzer/model/metadata artifact hashes (§5). For each item it also freezes:

- requested Track ID and original Track/Album identity relations, including normalized Track Identity key;
- the Host's Effective Metadata display snapshot and correction-policy version for review context;
- current Preferred Media File ID/path when one exists, per-file size/mtime/content-hash evidence when available, and the global scanner generation for provenance only;
- existing Enrichment source/analyzer/worker/model provenance and an optimistic existing-Enrichment version;
- requested order and a Host idempotency key.

Later Album membership additions do not join the frozen batch. A retained Track with no Preferred Media File, a missing/unreadable file, or a file that is not a regular file inside the read-only Music root produces a per-item `preferred_media_file_unavailable` or `source_unavailable` failure. The runner never falls back to another encoding.

### 2.1 Duplicate and overlapping submissions

- Repeating the same Host idempotency key and canonical payload returns the original batch without a second write. Reusing the key for a different payload is a conflict.
- A new selection overlapping any Track in a `pending`, `running`, or `canceling` batch is rejected with HTTP 409 and links to every conflicting batch. The check and insert are serialized in one immediate write transaction; the UI does not silently remove overlaps.
- A selection may overlap terminal batches. The new review must show the current existing Enrichment and decide between validated reuse and explicitly acknowledged replacement.
- Issuing a runner credential or retrying a browser POST does not bypass these rules. Only one current attempt can claim an item.

### 2.2 Existing Enrichment and replacement consent

The review labels each existing row as `reusable`, `stale-source`, `different-fingerprint`, `partial-descriptors`, or `provenance-insufficient`.

- `reusable` requires the current Preferred Media File ID/path and actual source SHA-256 to match, a valid sidecar, and exact equality of the complete analysis fingerprint defined below. Minimal/legacy imports with insufficient provenance are not guessed to be reusable.
- A reusable row produces a `succeeded` item with result `reused`, without inference or a second ranking invalidation.
- Missing Enrichment may be analyzed after the normal selection confirmation.
- Replacing any stale, different, partial, or provenance-insufficient row requires an explicit batch-level acknowledgement after the review shows what will be replaced. The old active row remains untouched until a complete replacement passes every import check and commits. Failed analysis, cancellation, and validation errors never delete or overwrite it.
- If existing Enrichment changes after the review (including through the manual import route), the optimistic version check fails with `existing_enrichment_changed`; the queue does not overwrite the newer row under stale consent. The Host must create a fresh reviewed selection.

This retains ADR-0006's one-active-row upsert contract. Queue history retains prior source/model provenance for audit, not a second active evaluation.

## 3. State machines and fencing

### 3.1 Batch states

| State | Meaning | Allowed transitions |
| --- | --- | --- |
| `pending` | Frozen selection; no current runner lease. Credential issuance alone does not change this state. | `running` on a valid lease; `canceled` on Host cancellation; `failed` if selection-time item failures leave no viable work. |
| `running` | One runner instance holds the current attempt; zero or one item is in flight. | `canceling` on Host cancellation; `pending` only through an explicit Host resume after the old runner is confirmed stopped or its lease is expired; a terminal state when all items are terminal. |
| `canceling` | Cancellation is committed. New claims, adoptions, checkpoints, and imports are rejected while the runner is asked to stop. | `canceled` on runner acknowledgement or explicit Host recovery after lease expiry/loss or confirmed external-process stop. |
| `succeeded` | Every item succeeded, including validated reuse and explicitly reported partial-descriptor success. | Terminal. |
| `partial` | At least one item succeeded and at least one failed; cancellation was not requested. | Terminal. |
| `failed` | No item succeeded and at least one failed, or a fatal batch error prevented completion. A fatal error after earlier successes yields `partial`; unstarted items receive `batch_aborted` failures. | Terminal. |
| `canceled` | The Host requested cancellation. Earlier successes/failures remain historical; every unfinished item is canceled. | Terminal. |

Terminal batches are immutable apart from correcting display-derived coverage views. Retry means creating a new explicitly reviewed batch, optionally linked as `retry_of`; it never reopens a terminal batch. App restart alone never performs a transition or starts pending work.

### 3.2 Item states

| State | Meaning |
| --- | --- |
| `pending` | Not started in the current attempt. |
| `in_progress` | Source hashing, analysis, or import is active under one attempt; a phase field identifies which. |
| `analyzed` | A complete sidecar checkpoint and measured durations are durably stored in app-owned storage, but active Enrichment has not changed. |
| `succeeded` | Import committed, or an exactly matching existing row was validated for reuse. `result` distinguishes `analyzed`, `reused`, and `partial_descriptors`. |
| `failed` | A structured per-Track failure is terminal for this batch. |
| `canceled` | Host cancellation ended unfinished work; any unimported checkpoint is provenance only. |

Normal transitions are `pending → in_progress(analysis) → analyzed → in_progress(import) → succeeded`. The second claim is an explicit **checkpoint adoption**: it atomically changes an `analyzed` item to `in_progress(import)` under the current attempt only after revalidating the stored sidecar/source hashes, Track Identity, Preferred Media File, existing-Enrichment version, and batch fingerprint. Thus an old attempt's checkpoint is not importable until a new attempt adopts it. Validation can take `pending → succeeded` for reuse or any nonterminal state to `failed`; cancellation takes any nonterminal state to `canceled`.

Explicit resume after runner loss is phase-aware: stale analysis/checkpoint work returns to `pending`; stale `in_progress(import)` returns to `analyzed` so the durable checkpoint can be adopted again; an already `analyzed` checkpoint is retained. Checkpoint/import replay follows §3.3: it is an authenticated read-only lookup only for non-cancellation outcomes while attempt replay authority remains valid. After `canceling`/`canceled`, no import replay is allowed; only status/operator reconciliation is available. A different or old attempt receives 409 for mutations and cannot use runner status. Only a currently authorized attempt can read runner status; the Host detail view remains readable.

### 3.3 Attempt and transaction fence

Every runner mutation carries `batch_id`, a random `attempt_token`, and `runner_instance_id`. A lease records a monotonically increasing attempt number, credential generation, and persisted `heartbeat_expires_at`. All claim/adopt, checkpoint, failure, heartbeat, cancellation-acknowledgement, finish, and import writes compare the attempt, runner instance, and expected item state/phase. An old attempt receives HTTP 409 and can neither checkpoint, adopt, nor import.

A batch also has a monotonically increasing credential generation. Reissue, resume, and cancellation revoke every earlier unused credential; resume revokes earlier attempt tokens. Cancellation immediately revokes all outstanding credentials and every attempt's work authority, while allowing only the current attempt's control heartbeat/cancellation acknowledgement until terminal `canceled`, when that remaining authority is also revoked. Normal terminal completion instead leaves the current attempt valid only for status/idempotent replay until its expiry, never for new work. Only SHA-256 hashes and expiries of credentials/attempt tokens are stored, never their raw values. Credential exchange, single-use consumption, fingerprint comparison, active-runner exclusion, and attempt creation are one immediate transaction. The raw credential is returned once to the Host and never placed in a URL or rendered again.

Browser POSTs retain same-origin/Origin/Host and expected-authority checks plus idempotency keys, but those checks are not authentication. Runner APIs require the issued capability **and an externally enforced Host-loopback listener/firewall/namespace**. The current server binds `0.0.0.0` and does not supply peer connection info, so H does not claim app-level peer-loopback verification. Runner routes remain disabled until the maintainer records that external restriction and non-loopback rejection evidence; no remote-runner mode is designed. Later Member exposure requires a new authentication design.

Every idempotent checkpoint/import/normal-finish retry first authenticates the attempt and performs a **read-only idempotency lookup before the new-mutation state fence**. A matching committed response is returned without another write only while the batch is `running` or normally terminal (`succeeded`, `partial`, or `failed`) and the attempt's replay authority is unexpired. If the batch is `canceling`/`canceled`, the attempt was revoked/resumed, or the key/payload differs, checkpoint/import replay is refused with 409. **The only exception is the current attempt's idempotent cancellation-acknowledgement duplicate while `canceling`, governed exclusively by §4; after `canceled`, that duplicate also receives 409.** Cancellation always requires status/operator reconciliation rather than checkpoint/import replay. A request with no committed record may proceed only through the full new-mutation fence below. The lookup never restores revoked authority, and after terminal cancellation the Host detail is authoritative.

For a **new import** (not the read-only replay above), the app must refactor the existing importer narrowly so that one `BEGIN IMMEDIATE` transaction:

1. verifies the attempt/item fence, `in_progress(import)` phase, and that the batch is still `running` (not `canceling`);
2. rechecks Track ID, normalized Track Identity key, Preferred Media File ID/path, per-file scanner content hash when present, and the reviewed existing-Enrichment version. The global scanner generation is provenance/ranking-staleness evidence, **not** an import fence for unrelated Library changes;
3. verifies that the stored checkpoint's sidecar SHA-256, source SHA-256, and complete analysis fingerprint equal the batch manifest values and that both model roles remain allowlisted;
4. upserts the single active Track-level **Enrichment** row;
5. marks the item `succeeded`, appends its complete measured sample, and updates batch progress; and
6. calls the existing Up Next ranking-input invalidation in the same transaction.

The app independently hashes the actual Media File immediately before this transaction using the existing canonical-path, regular-file, read-only checks, then rechecks database preference inside the write transaction. The read selector does not continuously rehash after import; scanner reconciliation remains necessary, and H does not claim protection against a malicious concurrent writer.

## 4. Runner checkpoint and cancellation protocol

A future external queue worker reuses the existing sidecar schema and analyzer identity but adds a supervisor around each Track analyzer child process. Its approved manifest and actual-versus-expected authority are defined in §5.

1. **Lease.** Hash the worker/analyzer/FFmpeg artifacts and all four model/metadata artifacts, then present the actual evidence and complete fingerprint. Any mismatch rejects the atomic credential exchange before audio is opened; the batch remains `pending` with a setup error.
2. **Claim or adopt.** Atomically claim the next `pending` item for analysis, re-reading its per-Track source and existing Enrichment without substituting a source. To use a checkpoint, explicitly adopt its `analyzed` item into `in_progress(import)` under the current attempt using the transition in §3.2; a new attempt cannot import the old attempt's checkpoint directly.
3. **Hash and analyze.** Hash the source before analysis, run the child analyzer, and hash it again afterward. Rehash worker/model artifacts and ask the app to recheck preference at checkpoint. A source/preference mismatch fails only that item; a worker/model/fingerprint/allowlist mismatch aborts the batch rather than mixing configurations.
4. **Checkpoint.** Send complete sidecar bytes, sidecar SHA-256, source evidence, full worker/artifact fingerprint, warnings/errors, and phase durations. The app requires the complete queue provenance envelope (the manual importer's lenient minimal sidecars are insufficient), revalidates per-item preference/identity/existing-Enrichment state, and stores the bytes/content hash before acknowledging `analyzed`. If the runner crashes before acknowledgement, its local sidecar may be uploaded on explicit resume only after all expected/actual hashes still match; otherwise the item returns to pending analysis.
5. **Adopt and import.** Import only the app-held checkpoint after the current attempt's adoption, never a mutable host path. A crash after adoption but before import returns the item to `analyzed` on explicit resume; a crash after commit is safe because item success and Enrichment commit together. A lost checkpoint after analysis may require reanalysis, but can never cause a false success.
6. **Finish.** The server derives the terminal state from item outcomes; a runner cannot declare success while nonterminal items remain.

No automatic retry loop is allowed. After an ambiguous transport failure, the same attempt may use the read-only replay lookup in §3.3 only for a non-cancellation outcome while its authority remains valid; the current attempt reads status and follows the adoption rule, while an old attempt is rejected. After `canceling`/`canceled`, checkpoint/import replay is forbidden and the Host/operator reconciles status. A genuinely failed item requires a new Host-reviewed batch.

### Cancellation with an in-flight analyzer

Host cancellation first commits `running → canceling` (or `pending → canceled`) and revokes all outstanding credentials and work authority. Only the current attempt's control/acknowledgement channel remains until terminal cancellation. From that instant, claims, adoptions, checkpoints, and imports fail closed even if the analyzer later returns valid bytes. While the child runs, the runner's supervisor concurrently polls control responses, terminates the current analyzer child process group, waits, and escalates to a kill if necessary; it then acknowledges cancellation. No subsequent Track starts.

Already imported Enrichment is not rolled back. Unimported checkpoints remain labelled as such and cannot be imported by the canceled batch. If the runner disappears, the UI keeps `canceling` visible with “imports blocked; external process status unknown” until acknowledgement or explicit Host recovery. Terminal `canceled` means the app will accept no more work for that batch; it is not represented as proof that an unresponsive host process died.

Cancellation acknowledgement carries an idempotency key. A duplicate received before the terminal transition returns the stored acknowledgement without side effects; once `canceled`, remaining attempt authority is revoked and acknowledgement replay receives 409 rather than restoring work authority, with the Host detail as the reconciliation record. A separate explicit Host `recover-cancellation` action is valid only from `canceling` after lease expiry/loss or confirmed external-process stop: it atomically cancels unfinished items, marks the batch `canceled`, records whether external stop is known, and revokes remaining attempt authority. Credential reissue is forbidden in `canceling` and never routes it through `pending`; repeated recovery after `canceled` returns the stored status without mutation.

## 5. Provenance, source, and model/hash validation

The Host explicitly selects a maintainer-approved **runner manifest** at creation. That logical manifest pins the expected canonical `analysis_fingerprint` and covers:

- sidecar/queue-envelope and app-importer schema versions;
- queue-worker binary SHA-256, analyzer implementation/version, Essentia runtime and NumPy versions and runtime-artifact hashes, and FFmpeg version/binary SHA-256;
- embedding and classifier names, versions, role-specific graph SHA-256 hashes, and both metadata SHA-256 hashes;
- sample rates, classifier inputs/outputs, aggregation, threshold semantics, and loudness algorithm; and
- the app's expected role-specific model allowlist hashes.

Creation freezes the manifest ID and canonical hash. Credential issuance revalidates manifest approval and the current app allowlist; lease requires exact equality between that expected fingerprint and the worker's actual evidence before any claim. A manifest/allowlist change before lease leaves the batch `pending`; one after lease fails the current item and aborts the batch rather than mixing configurations. Completed items retain their original provenance, no replacement is downloaded, and a new explicit batch/manifest review is required.

Validation authority is deliberately divided. The **app independently** computes the expected fingerprint from the approved manifest/current allowlist; validates the complete queue envelope and sidecar structure; checks both graph hashes against its own role allowlist; hashes the actual Media File; and fences attempt, Track Identity, preference, and existing-Enrichment state. The **approved worker attests** its actual host-side worker/analyzer/FFmpeg/model/metadata hashes, which the app compares exactly with the manifest. Unless a separate reviewed shared mount exists, the app cannot independently hash those host artifacts; the maintainer must verify the manifest and artifacts out-of-band before real C or H execution. This detects accidental changes but is not proof against a malicious Host-controlled binary.

The worker rehashes host artifacts at lease and before each new analysis. Queue checkpoints/imports require this complete provenance; the manual importer's lenient optional fields do not satisfy the queue contract. The fingerprint deliberately excludes descriptive corrections, display titles/genres, timestamps, and output paths. Model URLs remain provenance strings, never requests.

Changing the app allowlist does not silently rewrite or delete old Enrichment. Existing `/metadata` “current” means source-current under ADR-0006; H adds a separate `accepted-configuration` indicator and does not silently change ranking's read-time model policy. Any read-time allowlist enforcement is a separate reviewed ranking decision.

## 6. D correction and Effective Metadata contract

Enrichment remains Track-level and derived only from the current Preferred Media File's bytes. **Effective Metadata remains per User** and is not an analyzer input or a substitute for sonic Enrichment.

- Title, Album, ordered Artist display, genre, and identifier corrections never choose a source, re-key Track Identity, merge/split entities, or alter the analysis fingerprint.
- An `enrichment_note` is displayed beside the item with its User/source/timestamp, but it never supplies BPM, key, energy, loudness, genre scores, current/stale status, or recommendation values. Clearing a note changes none of those.
- Experimental classifier outputs remain analyzer outputs, not corrected ground-truth genres. D's effective genre overlay and the 87-class score map remain separate values.
- A correction during processing does not cancel or restart the batch and does not invalidate a source checkpoint. D's correction writer and each successful Enrichment import independently invalidate prepared ranking inputs; H does not automatically regenerate them.
- Coverage reads combine current source-derived Enrichment with the viewing User's current Effective Metadata at read time. The batch's older display snapshot remains historical and is not represented as the User's current view.
- Saved Mixes and listening history remain immutable/unchanged. Actual identity repair remains outside H.

## 7. Progress and measured ETA

### 7.1 Measurements and progress

The runner uses a monotonic clock for active work and persists nonnegative durations for `source_hash`, `analysis` (with existing genre/low-level/loudness phases), `checkpoint`, and `import`, plus `total_active`. A checkpoint stores the phases completed so far; `total_active` becomes a complete ETA sample only after successful import. Pending time, browser think time, runner-offline time, cancellation waits, and app downtime are not active analysis time. UTC timestamps separately record when phases actually occurred.

Progress is `terminal items / requested items`, with pending, in-flight, analyzed-not-imported, succeeded, failed, and canceled counts shown separately. An in-flight item is never counted complete. Reuse and failure are reported separately from new analysis and from current Library coverage.

### 7.2 ETA formula and honesty rules

For sequential newly analyzed items that reached `succeeded` through import in the same batch and `analysis_fingerprint`, let `S` be their complete persisted `total_active` measurements, including checkpoint and import. Let `R` be the number of nonterminal items still requiring analysis or import, including the current in-flight item and adopted/analyzed checkpoints but excluding validated reuse. Only when `S` is nonempty:

```text
mean_active_seconds = sum(S) / count(S)
remaining_active_seconds = R × mean_active_seconds
```

This is a deliberately conservative remaining-item estimate: it does not subtract work already performed by an in-flight or analyzed item, and phase progress is shown separately rather than hidden in the number. The UI shows the sample count and observed min/max alongside the mean-based estimate. Reused items, setup waits, failed attempts, and incomplete checkpoint-only measurements do not enter `S`; their times remain visible separately. The estimate is not a guarantee and does not use audio duration as a proxy for analyzer cost.

Before the first successfully imported measured item, ETA is **unknown**, not zero and not the Volkerball pilot's 9.89 s/Track. The handoff's 6–8 day whole-Library extrapolation is never reused as a batch ETA. A model/fingerprint change invalidates the sample for any new batch.

A calendar completion timestamp is shown only while `running` and `now < heartbeat_expires_at`: `now + remaining_active_seconds`. “Fresh” therefore means the persisted lease expiry, not an invented UI timeout. While pending, canceling, resumed-but-unleased, or heartbeat-expired, the UI shows measured active work remaining if available and **calendar ETA unknown**. Multi-day estimates are rendered as days/hours/minutes with the sample count and last heartbeat, so a weekend offline does not look like continuous analysis.

## 8. Coverage, descriptor semantics, and licensing

The existing `/metadata` report remains the Library-wide, read-only coverage authority: available Tracks have a current Preferred Media File; unavailable retained Tracks are separate; current versus stale Enrichment is based on the current preferred source; missing values are neutral and coverage is not quality or recommendation eligibility.

The queue adds selected-batch and current-read reporting without changing that denominator:

- requested, available, unavailable, pending, in-flight, checkpointed, succeeded, failed, and canceled counts;
- historical `imported by this batch` separately from `currently source-current`, so a later preference change is visible without rewriting history;
- current missing/stale/source-current Enrichment and the existing row's analyzer/model/source fingerprint;
- separate presence counts for BPM, musical key, energy/RMS, and loudness/LUFS; a partial sidecar does not count missing descriptors as present; and
- separate valid/incomplete counts for the experimental 87-class score map and per-User correction/note counts, which never increment sonic coverage.

Queue detail is bounded by the 25-item batch; queue history uses keyset pages. Coverage GETs perform no analysis and no outbound requests.

**Low-level descriptors are not genre inference.** BPM, key, energy, and loudness are reported independently from the experimental MTG-Jamendo 87-class outputs. Those outputs are independent multi-label sigmoid scores, not mutually exclusive probabilities, calibrated confidence, or ground-truth genres; the existing 0.5 label threshold is illustrative and uncalibrated. C's `MIX_SONIC_WEIGHT=0` comparison does not disable experimental genre-score affinity in both arms and therefore does not validate the classifier. A maintainer GO for low-level transitions must not be described as classifier validation or as approval to expand ranking weights.

C's protocol evaluates the existing `local-mix-v1` ranker, **not** `local-up-next-v2`. The actual effective weights, exact binary, feedback contract, analyzer/runtime, and evaluated model hashes must be recorded rather than inferred from checkpoint defaults or the earlier spike. Explicit feedback is primary; Full Listens and Mix Plays are supporting evidence only, not proof of liking. H does not reinterpret a bounded reviewed-pool result as a whole-Library quality estimate.

The licensing limitations remain unchanged: the official MTG model page describes CC BY-NC-SA 4.0 while the downloaded `MODEL-LICENSE.txt` heading/legal text says CC BY-NC-ND 4.0 and also contains a BY-NC-SA link; the conflict is unresolved. Inspected Essentia wheel metadata declares AGPL-3.0-only. Models/runtimes are not redistributed by H. Local noncommercial evaluation, productionization, commercial use, and redistribution must not be conflated; the existing conflict blocks production/commercial/redistributed use until clarified and approved for the intended use. See [the Essentia batch contract](essentia-batch.md) and [ADR-0006](adr/0006-mix-candidates-optional-essentia-sidecar.md).

## 9. Smallest future integration surface

No application file is changed by this design. If separately approved, the smallest coherent implementation is:

| Surface | Future scoped change |
| --- | --- |
| `src/enrichment_queue.rs` (new) | Selection, logical records, state machines, capability/lease fences, checkpoints, measured ETA, coverage projections, and a self-contained router. |
| `src/lib.rs` | One module declaration; owned by the main integrator. |
| `src/routes.rs` | One merge of the self-contained queue router before `.with_state(state)`; no player/ranking routes change. |
| `src/enrichment.rs` | Narrowly expose existing sidecar validation and extract a transaction-bound import primitive accepting the queue fence; preserve the manual import route's behavior. |
| `scripts/essentia_queue_worker.py` (new) | External supervisor/worker reusing `essentia_batch.py` analyzer, hashing, and sidecar validation primitives. No downloader or scheduler. |
| Approved runner manifest and deployment evidence | Default-disabled logical enablement record, expected worker/artifact fingerprint, maintainer-verified Host-loopback listener/firewall/namespace, and read-only Music mapping. No host artifact is assumed to be independently readable by the app. |
| `templates/enrichment_queue.html` (new) | Explicit Album/Track selection, manifest review/consent, bounded queue history, quality-gate/licensing notice, and coverage link. |
| `templates/enrichment_batch.html` (new) | Frozen selection, credential/resume/cancel actions, progress/ETA, current coverage, provenance, and structured per-item failures. |
| `templates/metadata_coverage.html` | One queue link and one explicit per-Track selection link; existing corrected coverage remains authoritative. |
| `templates/album_tracks.html`, `templates/track.html` | One explicit selection link each, targeting a side-effect-free review URL. |
| Persistence | Only logical records/manifests described here. A separate maintainer review must approve physical persistence and assign a migration number only if that design requires one; this design does not create or assume a schema. |
| Tests (new) | Queue service/integration tests, fake-runner Python tests, external-listener non-loopback rejection evidence, and a focused Firefox script using disposable fixtures. |

`templates/base.html` needs no change because the existing Metadata navigation can reach the new queue link added to `templates/metadata_coverage.html`. `src/main.rs` also needs no change under this design: loopback restriction is an externally enforced deployment precondition, not claimed app middleware. No static asset, `static/app.js`, player file, ranking file, Cargo manifest/lockfile, or existing migration needs modification. Server-rendered forms and existing HTMX are sufficient; status polling targets only the current batch fragment and preserves the player.

### 9.1 Logical routes

All routes below live in the new self-contained router; this is one shared-router integration, not a set of edits scattered through player code.

| Route | Purpose |
| --- | --- |
| `GET /enrichment` | List bounded queue history and render a side-effect-free explicit selection/manifest review for supplied Album/Track IDs. |
| `POST /enrichment/batches` | Revalidate the review and idempotently create a `pending` batch; changed inputs return a fresh review, and no analysis starts. |
| `GET /enrichment/batches/:batch_id` | Render detail/progress/coverage; safe to poll. |
| `POST /enrichment/batches/:batch_id/credential` | For `pending` or interrupted `running` only, revalidate the manifest and atomically issue a one-time credential, revoking earlier unused credentials; resume revokes the old attempt and returns it to `pending`. `canceling`/terminal states receive 409. |
| `POST /enrichment/batches/:batch_id/cancel` | Idempotently request cancellation, revoke all credentials/work authority except current control/acknowledgement, and immediately fence claims/adoptions/checkpoints/imports and checkpoint/import replay (not the §4 acknowledgement duplicate). |
| `POST /enrichment/batches/:batch_id/recover-cancellation` | From `canceling` after lease expiry/loss or confirmed stop, atomically finish cancellation, cancel unfinished items, record stop knowledge, and revoke remaining attempt authority; never reissue a credential or return to `pending`. An idempotent retry after `canceled` returns stored status without mutation or restored authority; other states receive 409. |
| `POST /api/enrichment-batches/:batch_id/lease` | Atomically consume the credential, compare actual/expected fingerprints, exclude other runners, and create an attempt lease. |
| `POST /api/enrichment-batches/:batch_id/control` | Attempt-authenticated heartbeat/control response, including cancellation and resume state. |
| `POST /api/enrichment-batches/:batch_id/items/:item_id/claim` | Fenced atomic pending-item claim or analyzed-checkpoint adoption into `in_progress(import)`, with current-source review. |
| `POST /api/enrichment-batches/:batch_id/items/:item_id/checkpoint` | Store complete sidecar bytes, full provenance, and measured phase durations. |
| `POST /api/enrichment-batches/:batch_id/items/:item_id/import` | Perform the §3.3 read-only replay lookup for non-cancellation outcomes, otherwise validate and atomically import the adopted app-held checkpoint under the new-import fence; `canceling`/`canceled` always refuse import/replay. |
| `POST /api/enrichment-batches/:batch_id/items/:item_id/failure` | Store a structured per-item failure. |
| `POST /api/enrichment-batches/:batch_id/finish` | Validate final item counts or idempotently acknowledge cancellation; a duplicate while `canceling` returns the stored acknowledgement, while replay after `canceled` receives 409 and Host status is authoritative. Never force success or restore authority. |

There is deliberately no `/library/enrich`, automatic “start next,” model-setup, provider, or whole-Library route.

## 10. Required scenario stress tests

| Scenario | Required behavior |
| --- | --- |
| **Duplicate/overlapping selections** | Duplicate IDs or >25 items reject the entire creation. Same idempotency key/payload returns the original; key/payload mismatch conflicts. Overlap with any nonterminal batch returns 409 with links; terminal overlap requires fresh reuse/replacement review. Album expansion remains frozen. |
| **Credential reissue/resume/cancellation** | Reissue atomically revokes all earlier unused credentials; resume also revokes the old attempt; cancellation revokes every outstanding credential and all work authority, retaining only current control/acknowledgement until terminal cancellation. Only hashes/expiries persist, exchange is single-use and atomic, and replayed/stale capabilities cannot lease or mutate work. Cancellation recovery never reissues a credential or returns through `pending`. |
| **Unavailable Tracks** | Unknown requested Track, retained Track without a Preferred Media File, missing path, non-regular file, or unreadable source gets a stable structured item failure. No alternate encoding or fuzzy Track is analyzed; other items continue. Unavailable Tracks stay outside `/metadata`'s available denominator but inside batch accounting. |
| **Preferred Media File changes during a batch** | Before claim or after analysis, the old source fails `stale_preferred_media_file`; the new source is never adopted silently. Import rechecks preference in its write transaction. After a successful import, the item remains a historical success but current coverage becomes stale; no automatic reanalysis starts. |
| **Corrections during processing** | Source bytes, Track Identity, analysis fingerprint, and sonic values do not change. Notes never fabricate descriptors or coverage. Effective Metadata is read per User at display time; correction and import invalidations remain independent; saved Mixes/history do not change. |
| **Unrelated Library changes during a batch** | A global scanner-generation change is recorded for ranking/coverage staleness but does not reject an item whose own Track Identity, Preferred Media File, actual source hash, and existing-Enrichment version remain valid. A selected Track's identity/source change fails that item rather than re-keying or aborting unrelated work. |
| **Restart/resume** | App restart preserves state and starts nothing. A live runner can heartbeat only within its unexpired lease. Runner loss requires explicit Host resume, revokes old credentials/attempts, and applies the phase-aware transition in §3.2. A new attempt must adopt each valid `analyzed` checkpoint before importing it without reanalysis; old-attempt writes fail. For a non-cancellation outcome, same-attempt commit/response ambiguity uses the read-only replay lookup without duplicate upsert/invalidation; cancellation instead requires status/operator reconciliation. |
| **Cancellation with an in-flight analyzer** | `canceling` immediately revokes credentials/work authority and blocks claims, adoptions, checkpoints, imports, and import replay; only current control/acknowledgement remains. The supervisor terminates the child; late bytes cannot be imported. Prior commits remain, unfinished items become canceled, and an unresponsive external process is explicitly reported as unknown rather than falsely stopped. Host recovery finishes cancellation after lease expiry/loss or confirmed stop; terminal acknowledgement replay receives 409 and never restores authority. |
| **Model/hash changes** | Lease-time worker/artifact/fingerprint mismatch leaves the batch pending with a setup error. A mid-batch worker/model/metadata/fingerprint/allowlist mismatch fails closed and aborts rather than mixing configurations. A Media File source-hash/preference mismatch fails only the affected item and unrelated items continue. No download occurs; prior Enrichment retains its provenance; a new reviewed batch/manifest is required after configuration changes. |
| **Stale existing Enrichment** | It is visible in review and never counts as source-current. Exact full-provenance matches are reused; otherwise explicit replacement consent is required. Failed replacement leaves the old row intact, and a concurrent existing-row change invalidates stale consent. |
| **Partial per-Track failure** | Every failure includes item/Track/source/attempt, stage, stable code, safe message, timestamp, retryability, and structured details. Genre/map failure produces no importable sidecar. Low-level or loudness stage failure may produce an importable `partial` sidecar with null missing descriptors and retained errors. One item failure does not stop unrelated items; terminal batch state follows the counts above. |
| **Multi-day progress/ETA** | Measured active samples and checkpoints survive restart. ETA is unknown before a sample and calendar ETA is unknown while offline/stale; otherwise it uses only the formula in §7.2 with sample count/range and last heartbeat. Neither the 9.89 s pilot average nor the 6–8 day Library extrapolation is substituted. |

## 11. Future acceptance evidence (not run now)

Implementation must use disposable SQLite databases and fixture Media Files under `/tmp/opencode`, a read-only Music fixture, fake analyzers/child processes, and a fake clock. Tests must prove every scenario above plus:

- 25 items accepted and 26 rejected without partial creation; no Library-wide route or automatic pending-batch start after restart;
- one active runner, cross-batch overlap serialization, credential-generation revocation, old-attempt fencing, and idempotent browser/runner retries;
- complete sidecar checkpoint recovery and explicit new-attempt adoption, with crash injection after checkpoint, after adoption, before commit, and after commit/response loss followed by both normal completion and cancellation; acknowledgement-response loss with duplicate-while-`canceling` returning the stored response and post-`canceled` replay returning 409, Host cancellation recovery, source/model hash mismatch, and import/commit atomicity;
- unrelated global scanner-generation changes versus selected-Track identity/source changes;
- approved migration execution/restart on disposable copies and protected full-row snapshots for Track Identity, Full Listens, Playback Sessions, Mix Plays, saved Mixes, corrections, and existing Enrichment except the explicitly acknowledged replacement;
- byte-for-byte unchanged Media Files, a transport fake that rejects every runner outbound/non-loopback request, invalid-capability app tests, and deployment-harness evidence that the external listener/firewall rejects non-loopback runner API peers;
- ETA with no imported sample, complete measured samples across attempts, persisted heartbeat expiry, and multi-day formatting; and
- Firefox coverage of explicit Album/Track/manifest review, replacement consent, progress, cancellation, structured errors, coverage links, and uninterrupted playback/HTMX navigation.

Fake tests are not real Essentia compatibility or recommendation-quality evidence. C-evaluation and H-runner pinned-model execution are separate explicit maintainer validation actions at their respective gates below; neither is authorized by this design or by fake tests.

## 12. Exact implementation and execution gates

The order is mandatory. C-evaluation approval and H-runner approval are separate actions; neither this design nor one approval substitutes for the other.

1. **Design/ADR approval.** Maintainer and main integrator accept this contract, proposed ADR-0011 and its explicit ADR-0003/0006 relationship, the external-runner deployment/credential path, externally enforced loopback boundary, runner-manifest approval process, 25-item operational bound, and one-active-queue-runner limit. Independent design review blockers must be resolved.
2. **D precondition.** D's correction/coverage contract remains integrated. Before H production implementation, either complete the shared recommendation/cache/prepared-list wiring identified in §1.3 or record a maintainer-approved deviation accepting that limitation. Any later change to Effective Metadata or identity boundaries requires re-review of H.
3. **C plan and pre-registration before results.** In a separate explicit maintainer evaluation action, construct the representative reviewed sample, record actual ranker/weight/binary/feedback contracts and safety plans, and identify any new Enrichment the sample requires. Before any ranking response is collected, define supported numeric **explicit-feedback-primary** criteria and rationale. Mark both top-level `status` and `acceptance_threshold.status` as `PRE_REGISTERED`; fill `pre_registration.registered_by`/`registered_at`, keep `results_seen: false`, and keep `go_no_go.status: PENDING` with `go_no_go.decision: null`. Hash and preserve those exact bytes before evaluation. Operational limits in H are not quality criteria.
4. **C-specific setup/inference approval, then C results.** Before real C ranking results, a separate maintainer action must approve the exact C worker/analyzer/runtime/model/metadata manifest and hashes, any required real setup/download/inference, read-only Music, network isolation, resources, disposable DB copies, and local-noncommercial-evaluation licensing. The harness itself performs no inference. After any separately approved sample Enrichment exists, run the reviewed harness without changing production ranking. It may mark criteria PASS/FAIL/NOT_MEANINGFUL but leaves go/no-go PENDING.
5. **Separate C GO/NO-GO.** After seeing results, the maintainer must separately record GO or NO-GO with reviewer/date/rationale, the preserved pre-results hash, and the approved low-level/classifier/ranking scope. PENDING or NO-GO blocks H production implementation. Editing or inventing a threshold after results invalidates the evaluation; a bounded reviewed-pool GO is not whole-Library proof.
6. **H production implementation and persistence approval.** A valid GO within the evaluated scope, design/D approval, **intended-use licensing clarification/approval satisfying ADR-0006**, and an approved physical persistence design are all required before production implementation. A migration number must be separately assigned only if that design requires one; do not use or create 0018 unless the maintainer explicitly assigns it then. Before all these approvals, work is limited to documentation and any explicitly approved nonproduction disposable fake-analyzer prototype, not production code or deployment.
7. **H-runner setup/inference approval.** After implementation, a new explicit maintainer action must approve the exact H runner manifest/binary/artifacts, real setup and pinned-model validation, read-only Music mapping, external loopback/network controls, resource budget, and intended-use licensing. C's setup approval and fake tests do not carry over automatically and do not authorize H inference.
8. **H acceptance/deployment.** During implementation/acceptance, execute the approved migration on disposable copies. Complete disposable integration/Firefox/independent review, checkpoint-adoption/cancellation/recovery/replay/provenance/coverage/no-outbound evidence, external non-loopback rejection evidence, and backup/restore/rollback plus protected-data preservation before **production** migration execution or enabling the Host UI/runner.
9. **Whole-Library action, if ever requested.** This is a new explicit maintainer decision after H exists and is accepted, a fresh backup/rollback rehearsal exists, actual measured batch durations support the expected multi-day cost, and that cost and licensing are accepted. H supplies no automatic whole-Library mode; any such run needs its own reviewed explicit selection/execution plan divided into bounded batches.

## 13. Maintainer inputs still PENDING

- C's representative sample, actual configuration, pre-registered numeric acceptance criteria, C-specific setup/inference manifest and safety/licensing evidence, results, GO/NO-GO, and exact approved descriptor/ranking scope.
- Completion of D's shared ranking/cache/prepared-list wiring or a written maintainer deviation; corrected ranking is not currently claimed.
- Ratification of proposed ADR-0011, H's external-runner operating model, loopback enforcement, credential/heartbeat lifetimes, 25-item safety bound, and one-active-queue-runner limit.
- Intended-use licensing clarification before H production implementation, plus approved physical persistence and a migration number only if required; no schema or number is approved here.
- Separate H-runner real Essentia/runtime/model setup and inference approval, actual worker/artifact hashes, read-only/network evidence, and resource budget.
- Any future whole-Library request, fresh backup/rollback evidence, and acceptance of measured multi-day cost. None is requested or authorized here.
