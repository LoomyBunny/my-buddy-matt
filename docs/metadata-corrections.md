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
History is available in the correction page's disclosed history section (newest 100 rows).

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

## Integrated correction policy and request flow

### Routes and navigation

The guarded correction routes are integrated at `/metadata/corrections/:track_id`.
The coverage template links to them. Metadata and Credits live under the secondary
`/host-tools` destination rather than equal-weight primary navigation; see
`host-tools-ui.md`. A bare `/metadata` request is a concise issue summary, while an
`issue` or `after` query explicitly reveals the bounded detail tables. Correction
original/effective values, raw observations, forms, and history use native progressive
disclosure without changing the write contract. POSTs require
`Sec-Fetch-Site: same-origin`, matching Origin/Host, and the Instance's
expected-authority guard. HTMX validation/conflict responses return a rendered
fragment with status 200 so the error is visible; non-HTMX clients retain the
original 400/409 status.

### Ranking, feedback, and profiles

`src/mixes.rs::tracks_from_rows` accepts the relevant User and applies
`apply_to_recommendation_tracks` before eligibility filtering and ranking. Track
and Album IDs, ordered Artist relations, sonic/history inputs, and eligibility
rules are unchanged. Title/Artist/Album overlays are display-only and do not
alter scores or order. The complete effective genre set intentionally feeds the
existing genre and feedback-affinity scoring, so a genre correction can change
scores and the ranker's resulting order without any separate re-ranking rule.
`load_genre_profile` uses `effective_listen_genre_counts` with the existing
Popular 30/90 cutoffs and its corrected candidate-row fallback.
`load_local_base_profile` uses the same effective Full Listen counts and
`effective_library_genre_counts` when history is empty. Top-eight ordering,
weight normalization, themes, and neutral empty profiles are preserved.

`src/feedback.rs::load_profile` obtains liked-Track genres through
`effective_genres` and counts each effective genre at most once per liked Track.
Direct Track signals, Artist affinity, and Artist exclusions continue to use the
unchanged identity relations. Thus corrected genres affect both ordinary
recommendation profiles and explicit-feedback affinity without changing direct
Track boosts.

### Daily cache, provenance, and save fencing

Each per-User `MixCache` entry and each generation key carries the
`corrected-metadata-v1` policy version, `correction_fingerprint`, and
`input_revision`. Candidate `selection_inputs_json` records the same values under
`corrected_metadata`. The fingerprint is computed in one SQLite snapshot across
all keyset pages. Cache hits require the day, genre mode, weights, feedback
fingerprint, correction fingerprint, and policy version to match. Revision and
scan generation remain generation/save fences and provenance, not Daily cache
identity, so Full Listens and rescans do not reshuffle an existing Daily page.

Daily generation uses at most **three** deterministic attempts. It reads the
revision and correction key, loads feedback, and checks the revision again before
returning a cache hit or installing a new generation. A changed revision discards
the attempt; repeated changes return an error instead of looping forever or
installing stale work. A post-install revision check removes the just-installed
per-User entry only if it still has the same correction key, without deleting a
newer generator's entry. Per-User generation serialization prevents an older
generator from overwriting a newer cache entry. Generation requires an idle
Library scan; a persistent non-idle scan or continuously changing inputs returns
a retry error after the bound rather than serving stale candidates. Revision-
driven generations and explicit manual Refreshes are new, unsaved Candidates;
they never inherit an older Mix's saved marker.

For an unsaved Candidate, saving captures the correction key before beginning the
write transaction and rechecks `input_revision` inside `BEGIN IMMEDIATE`.
Save-time cache retrieval also checks feedback and the complete correction key. The scan
generation must still match and be idle. A stale unsaved Candidate is rejected
with a refresh error rather than silently saved. An already saved Mix uses its
immutable idempotent path before current-input
fencing, including during a scan or after newer corrections.

### Prepared Up Next and active Sessions

`src/up_next/worker.rs::prepare_after_scan` reads `correction_fingerprint` inside
its existing before/after revision-consistency loop and includes it, plus the
policy version, in `input_fingerprint` for both empty and nonempty feedback
profiles. Input reading has the same three-attempt bound, and the immediate
prepare transaction rechecks the owner's feedback fingerprint as well as the
global revision. Existing scan/worker tokens, restart resume, and valid-work
reuse rules are unchanged. Corrected base batches and profiles therefore prepare
new runs after corrections, while an unchanged restart can reuse the same run.

Initial prepared reads apply `apply_to_playable_tracks_tx` in their existing
SQLite transaction. G's exhaustion refill path applies the same function in
`load_base_order_candidates_tx`, also in the same transaction and with the
relevant User. Both paths preserve candidate IDs, scores, and order; only the
current display overlay is applied.

A correction advances the revision, so a **new** prepared read becomes stale
until a successful new preparation. An active Session's refill remains pinned to
its original run: it keeps the original candidate IDs, scores, order, and run
provenance, while display fields may reflect the currently effective correction.
`current_provenance` reports the newer revision separately. A newer prepared run
rejects the old Session as before; neither path re-ranks or reorders the
client-held Playback Queue.

### Migration

Use the normal reviewed backup/migration process; `sqlx::migrate!` discovers
`migrations/0017_metadata_corrections.sql` automatically. There is no manual
UPDATE, backfill, file retagging, or protected-table rebuild. Re-running the
migrator is safe. Rollback requires the app's normal reviewed database restore
process; do not delete the new table as a substitute for a backup/rollback drill.

## Verification

The correction and recommendation suites use unique disposable databases under
`/tmp/opencode`, never the live DB/container. In addition to the original
coverage/provenance/conflict/restart checks, `tests/corrected_recommendations.rs`
covers corrected local and Daily ranking, liked-genre affinity, per-User
isolation, cache provenance, stale-save rejection, saved-Mix immutability, and
worker reuse. `src/mixes/correction_cache_tests.rs` injects deterministic
mid-generation corrections and proves retry plus the three-attempt bound.
`tests/up_next_refill.rs` proves corrected initial reads and Session-pinned
refill order/provenance. Protected snapshots include every column of identity,
history, Enrichment, and saved-Mix tables.

Run:

```sh
cargo test --locked --offline --all-targets
cargo fmt --all -- --check
cargo clippy --locked --offline --all-targets -- -D warnings
```

The focused Firefox suite is `scripts/metadata-corrections-browser-test.py`.
It creates a local fixture-derived FLAC with ffmpeg, uses a unique disposable
DB and read-only Music directory on separate ports, submits all four correction
forms, retries the first payload, checks HTMX player preservation and visible
conflicts, restarts the app, and compares full protected rows and Media File
bytes. Run it against the integrated binary with its expected-authority guard:

```sh
FIREFOX=/absolute/path/to/firefox BIN=target/debug/my-buddy-matt \
  python3 scripts/metadata-corrections-browser-test.py
```

The integrated browser run passes with four corrections, idempotent retry,
restart, HTMX player preservation, visible HTMX conflict handling, 100%
corrected genre/identifier coverage, neutral 0% sonic Enrichment coverage, and
unchanged full protected rows/Media File bytes. No live-service or outbound
provider check is part of this workflow.
