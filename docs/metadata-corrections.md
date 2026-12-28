# Metadata review and corrections

## Scope and safety

The `/metadata` report links each available Track to
`/metadata/corrections/:track_id`. The correction page is an explicit offline
workflow: it makes no provider request, starts no analyzer, and never opens a
Media File for writing. Migration **0017** adds only the app-owned
`metadata_corrections` table and indexes. It does not alter or rebuild Tracks,
Artists, Albums, Media Files, Full Listens, Playback Sessions, Mix Plays, saved
Mixes, or Enrichment.

Corrections are **per-User**. The current application has a single Host, so the
HTTP handler records that Host; the write API accepts a User ID for future
Member-aware integration. A Member must never be able to supply another User ID
through a form. When authentication is added, replace the Host lookup with the
authenticated User before exposing the form to Members.

See [ADR-0010](adr/0010-metadata-corrections-are-per-user-overlays.md) and the
glossary entries for **Metadata Correction** and **Effective Metadata**.

## Stored provenance and write contract

Each append-only row contains:

- Track and User IDs;
- field and value key;
- `set` or `clear` operation;
- source/evidence string (1–128 characters);
- exact raw value, server-computed normalized value, and server-computed display
  value (up to 4096 characters each);
- idempotency key and optional superseded row ID;
- UTC creation timestamp.

The server, not the browser, computes normalization. Core display values use
Unicode NFC and trimming for the stored display value, and the scanner's
conservative NFC / case-fold normalization for the stored normalized value.
Coverage and recommendation reads both use the display value, while raw input
remains byte-for-byte provenance. Newly corrected genres use that same
normalized component. Identifier values are validated with the existing
`metadata_tags` rules; MBIDs/AcoustIDs are lowercased and ISRCs are uppercased
with hyphens removed. Clearing malformed identifier evidence is allowed, but
clearing never makes that evidence valid.

The latest row for a `(User, Track, field, value_key)` is effective. A different
raw value (which can affect genre clear matching), normalized value, display
value (including case-only changes), or operation for an existing current
correction is rejected with a conflict unless `supersede = true`; the new row
then points to the previous row.
Original scanner conflicts do not require supersession and are never deleted.
History is visible on the correction page (newest 100 rows).

`idempotency_key` is unique per User. Retrying the same canonical payload
returns the original row without a second write or ranking invalidation;
reusing the key for a different payload is a conflict. The rendered forms carry
unique server-generated keys so browser retries are safe. Direct
callers of `store_correction` must provide a stable key (1–128 ASCII letters,
digits, `-`, `_`, `:`, or `.`).

Every genuinely new correction increments `up_next_state.input_revision` in the
same immediate transaction. This conservatively makes old prepared lists stale;
an idempotent retry does not increment it.

## Effective Metadata policy (`corrected-metadata-v1`)

| Field | Effective behavior | Identity/ranking boundary |
| --- | --- | --- |
| `title`, `artist_names`, `album_title` | Latest set supplies display text; clear supplies a blank/unknown display value. | Display only. Does not change `tracks`, `artists`, `albums`, `track_artists`, or `normalized_identity_key`. Core coverage still requires the original normalized identity key, so a display correction cannot silently repair identity. |
| `genre` | Key is the normalized genre. Set adds that canonical value; clear removes the matching stored value. Original stored genre strings remain verbatim, and clear matches either the normalized key or exact raw stored value. Explicit `unknown` is a neutral clear for the matching value. | Recommendation genre relations and genre profiles use the same SQL/Rust rules. Blank/`unknown` and an empty set are neutral, never an eligibility filter. Original `track_genres` and Media File genre rows are unchanged. |
| `identifier` | Key is the identifier kind. Set overrides that kind in the effective view; clear removes that kind from the effective view. | Advisory evidence only. Does not confirm MusicBrainz, alter verification, or merge/split identity. Original valid, invalid, and conflicting observations remain visible. |
| `enrichment_note` | Latest set/clear controls a visible review note. | Does not replace analyzer values, change current/stale Enrichment coverage, or affect scoring. Actual Enrichment replacement requires the explicit sidecar import or a separate reviewed design. |

Coverage shows effective title/Album/Artist display values, effective genres and
identifiers, original-versus-effective identifier conflicts, genre-sequence
conflicts, retained core identity diagnostics, and Enrichment review notes.
Genre conflict detection compares normalized genre sequences across current
Media Files; it is a review signal, not proof that multiple genres are wrong.
For legacy fallback only, both SQL and Rust use SQLite-compatible ASCII
lower/trim so an unknown-only relation cannot hide a legacy display genre and
Unicode case-folding cannot make the two read paths disagree. Original stored
values are not silently canonicalized or merged. The correction page labels an
active legacy fallback explicitly (for example, `legacy fallback: Rock`) while
retaining an unknown-only relation in the original-value column. Stale
Enrichment is included in conflict review, and original invalid identifier
evidence remains in the
review filters even after an effective correction. The scanner does not retain all
raw per-file core Tags, so the slice surfaces existing identity diagnostics but
does not claim automatic raw core-Tag conflict detection.

The public policy API is in `src/metadata_coverage/corrections.rs`:

- `load_effective_metadata` / `effective_genres` for per-User read models, with
  `load_effective_metadata_tx` for a caller-owned snapshot;
- `apply_to_recommendation_tracks` for display/genre overlays on existing
  `MixTrack` DTOs (IDs, Artist relations, sonic scores, and history are left
  unchanged), `apply_to_playable_tracks` for prepared `PlayableTrack` DTOs, and
  `apply_to_playable_tracks_tx` for the same display policy inside an existing
  SQLite transaction. Policy loads use one snapshot and one correction-version
  read. `apply_to_recommendation_tracks` assigns the complete effective genre
  set even for uncorrected Tracks, keeping legacy DTO fallback identical to
  profile queries;
- `effective_listen_genre_counts` and `effective_library_genre_counts` for the
  existing top-eight profile queries;
- `correction_fingerprint` for cache and prepared-run provenance;
- `CORRECTED_METADATA_POLICY_VERSION` for explicit policy versioning.

## Main-integrator wiring

### Routes and navigation

`src/lib.rs` already declares `metadata_coverage`; this workstream declares its
child module from `src/metadata_coverage.rs`, so **no `lib.rs` edit is needed**.
In `src/routes.rs`, inside `router(state)`, merge the self-contained router
before `.with_state(state)`:

```rust
.merge(crate::metadata_coverage::corrections::router(state.pool.clone()))
```

The router is generic over the application state, so this merge type-checks both
before `with_state` in the stateful app and in a stateless external harness. It
wires both GET and POST at `/metadata/corrections/:track_id` and supplies the
SQLite pool through `Extension`. The owned coverage template already links
to the workflow, and the existing `/metadata` navigation item is sufficient;
no `templates/base.html` edit is required. If a separate direct navigation item
is desired, it belongs to the integrator's shared-navigation change.

The module checks `Sec-Fetch-Site: same-origin` and matching Origin/Host on POST.
Before production exposure, put the Instance's existing expected-authority
allowlist in front of this POST as well (the same policy used by explicit
MusicBrainz actions), or move that guard into a shared layer. Do not relax the
same-origin check to make tests or scripts pass. For HTMX form validation and
conflict responses, the handler intentionally returns the rendered error
fragment with status 200 because HTMX does not swap ordinary 4xx responses;
non-HTMX clients retain the original 400/409 status.

### Recommendation and cache wiring (required before claiming corrected ranking)

This workstream intentionally does not edit shared ranking files. The policy
API is implemented and tested, but the existing ranker does not call it until
the following shared integration is made:

1. In `src/mixes.rs`, change `tracks_from_rows` to accept `user_id`, build a
   mutable `Vec<MixTrack>`, call
   `apply_to_recommendation_tracks(pool, user_id, &mut tracks)`, and return it.
   Update all five call sites (daily eligible/fill rows, local base batches, and
   local current/candidate rows); each already has the relevant User in scope.
   Map the policy error through the existing `MixError` internal constructor.
2. In `load_genre_profile`, replace the raw `track_genres` Full Listen query
   with `effective_listen_genre_counts(pool, user_id, cutoff)`. Preserve the
   existing Popular 30/90 cutoff choice and the fallback to the already
   corrected `rows` when history is empty. In `load_local_base_profile`, use
   `effective_listen_genre_counts` and, when empty,
   `effective_library_genre_counts`; preserve the existing weight normalization,
   top-eight ordering, theme selection, and neutral empty-profile behavior.
3. In `src/feedback.rs::load_profile`, replace the raw liked-Track
   `track_genres`/legacy query and fallback loop with
   `effective_genres(pool, user_id, liked_track_ids)` and aggregate each
   effective genre once per liked Track. This keeps explicit-feedback genre
   affinity on the same corrected policy; Artist exclusions and direct Track
   signals remain based on unchanged identity relations. Preserve the existing
   early return when there are no liked Tracks.
4. Include `correction_fingerprint(pool, user_id)` in the daily Mix cache key
   and candidate generation/provenance. The current `MixCache` key otherwise
   covers only day, genre mode, weights, and feedback, so a correction could
   leave a stale cached candidate. Fence candidate generation with the same
   before/after `up_next_state.input_revision` retry loop used for prepared
   runs: read revision, fingerprint, feedback and ranking inputs; generate the
   candidate; read revision again and retry if it changed before installing the
   cache entry. The fingerprint itself uses one SQLite snapshot across all
   keyset pages. Also check the fingerprint/revision when `get` returns a
   candidate for saving; saved Mix snapshots themselves must remain immutable.
5. In `src/up_next/worker.rs::prepare_after_scan`, read the correction fingerprint
   inside the existing before/after `input_revision` consistency loop and include
   it in `input_fingerprint` for both empty and nonempty feedback profiles. The
   correction writer already invalidates the revision; the fingerprint prevents
   an unchanged scanner generation from reusing pre-correction prepared data.
   The corrected `load_local_base_batch` and profile from steps 1–3 then prepare
   the new run. In `src/up_next.rs::load_candidates_tx`, call
   `apply_to_playable_tracks_tx` with the same `tx` on the returned mutable
   candidate slice before returning it. Do not substitute the pool-taking
   function: the transaction variant preserves `get_prepared_up_next`'s single
   read snapshot while showing current corrected display values without
   re-ranking or changing stored order. The body should end in the equivalent
   of `let mut candidates = ...; apply_to_playable_tracks_tx(tx, user_id,
   &mut candidates).await?; Ok(candidates)`. No click-time outbound request or
   automatic enrichment is added.

Until those shared edits are integrated, `/metadata` uses corrected coverage,
but recommendation ordering and cached/prepared candidates remain the existing
scanner-based behavior. This is an explicit integration limitation, not a claim
that corrected ranking is already live.

### Migration

Use the normal reviewed backup/migration process; `sqlx::migrate!` discovers
`migrations/0017_metadata_corrections.sql` automatically. There is no manual
UPDATE, backfill, file retagging, or protected-table rebuild. Re-running the
migrator is safe. Rollback requires the app's normal reviewed database restore
process; do not delete the new table as a substitute for a backup/rollback drill.

## Verification

The correction unit suite uses unique disposable databases under
`/tmp/opencode`, never the live DB/container. It covers raw/normalized/source/
User/timestamp provenance, original and effective conflicts, explicit
supersession, per-User isolation, idempotency before and after reopening the
DB, migration restart, recommendation DTO boundaries, neutral missing values,
HTTP same-origin enforcement, visible HTMX conflicts, case-only supersession,
stateful router merging, transaction-bound prepared reads, legacy-genre
SQL/Rust agreement, and dynamic full-row snapshots of every protected table
(including derived Mix Play evidence and all saved Mix snapshot columns). The original coverage tests remain in
`src/metadata_coverage/tests.rs`.

Run:

```sh
cargo test --lib metadata_coverage
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

The focused Firefox suite is `scripts/metadata-corrections-browser-test.py`.
It creates a local fixture-derived FLAC with ffmpeg, uses a unique disposable
DB and read-only Music directory on separate ports, submits all four correction
forms, retries the first payload, checks HTMX player preservation and coverage,
restarts the app, and compares protected rows and Media File bytes. Run it after
route integration with the real binary, or with an external harness that merges
`corrections::router` (as in this workstream's verification, which left shared
routes untouched):

```sh
FIREFOX=/absolute/path/to/firefox BIN=/path/to/integrated-app-or-harness \
  python3 scripts/metadata-corrections-browser-test.py
```

The workstream browser run passed with four corrections, idempotent retry,
restart, HTMX player preservation, visible HTMX conflict handling, 100%
corrected genre/identifier coverage, neutral 0% sonic Enrichment coverage, and
unchanged full protected rows/Media File bytes.
No live-service or outbound provider check is part of this workflow.
